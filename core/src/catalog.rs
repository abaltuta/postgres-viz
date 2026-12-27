use crate::analysis;
use postgres::fallible_iterator::FallibleIterator;
use postgres::types::{ToSql, Type};
use postgres::{Error, IsolationLevel};
use serde_json::{Value, json};
use std::collections::HashSet;

mod connection;

const CATALOG_SQL: &str = include_str!("catalog/catalog.sql");
const CONNECT_ERROR: &str =
    "cannot connect to PostgreSQL; check DATABASE_URL and server availability";

pub struct Capture {
    pub snapshot: Value,
    pub metadata: Vec<(String, Value)>,
    pub version: i32,
}

impl Capture {
    fn into_snapshot(mut self) -> Value {
        self.strip_column_type_oids();
        analysis::complete_evidence(&mut self.snapshot);
        self.snapshot
    }

    fn strip_column_type_oids(&mut self) {
        for column in self.snapshot["columns"].as_array_mut().unwrap() {
            column.as_object_mut().unwrap().remove("typeOID");
        }
    }

    #[cfg(test)]
    fn has_inventory(&self, category: &str) -> bool {
        self.metadata.iter().any(|(kind, _)| kind == category)
    }
}

fn filters(include: &[String], exclude: &[String]) -> (Option<Vec<String>>, Vec<String>) {
    // Process inclusions first so an exclusion cannot hide an explicitly requested schema.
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

fn catalog_query(version: i32) -> String {
    CATALOG_SQL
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
fn stage(name: &'static str) -> impl Fn(Error) -> String {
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

/// `worker_path` points to an executable that calls `parser_worker()` when passed `__native-parser`.
pub fn scan(
    db: postgres::Client,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
    worker_path: &std::path::Path,
) -> Result<Value, String> {
    let mut capture = capture(db, include, exclude, include_fk)?;
    analysis::analyze(&mut capture, worker_path)?;
    Ok(capture.into_snapshot())
}

fn capture(
    mut db: postgres::Client,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
) -> Result<Capture, String> {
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
    let params: [(&(dyn ToSql + Sync), Type); 3] = [
        (&include, Type::TEXT_ARRAY),
        (&exclude, Type::TEXT_ARRAY),
        (&include_fk, Type::BOOL),
    ];
    let stream = tx
        .query_typed_raw(&catalog_query(version), params)
        .map_err(stage("cannot query PostgreSQL catalogs"))?;
    let mut rows = Rows::default();
    stream
        .map_err(stage("cannot read catalog snapshot"))
        .for_each(|row| rows.add_json(row.get(0), row.get(1)))?;
    tx.commit()
        .map_err(stage("cannot complete catalog snapshot"))?;
    Ok(rows.finish(database, timestamp, identity, &include, &exclude, version))
}

#[derive(Default)]
struct Rows {
    objects: Vec<Value>,
    columns: Vec<Value>,
    edges: Vec<Value>,
    definitions: Vec<Value>,
    metadata: Vec<(String, Value)>,
}

#[cfg(test)]
pub(crate) fn call_type_fixture(records: &[&str]) -> Vec<(String, Value)> {
    let mut rows = Rows::default();
    for record in records {
        rows.add_json("call_type", record).unwrap();
    }
    rows.metadata
}

fn sort_catalog_rows<V, P: Ord>(rows: &mut [V], key: impl Fn(&V) -> (&str, P)) {
    rows.sort_by_cached_key(|row| {
        let (owner, position) = key(row);
        (owner.to_owned(), position)
    });
}

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

impl Rows {
    fn add_json(&mut self, category: &str, data: &str) -> Result<(), String> {
        match category {
            // These positions follow column_lines and edge_lines in catalog.sql.
            "column_batch" => {
                return Self::add_batch(
                    &mut self.columns,
                    &["id", "objectId", "name", "type", "position", "typeOID"],
                    data,
                );
            }
            "edge_batch" => {
                return Self::add_batch(
                    &mut self.edges,
                    &["id", "source", "target", "kind", "provenance"],
                    data,
                );
            }
            _ => {}
        }
        let mut value: Value =
            serde_json::from_str(data).map_err(|_| "invalid PostgreSQL catalog JSON")?;
        match category {
            "edge" => self.edges.push(value),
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

    fn add_batch(rows: &mut Vec<Value>, fields: &[&str], data: &str) -> Result<(), String> {
        for line in data.split('\n') {
            let values: Vec<Value> =
                serde_json::from_str(line).map_err(|_| "invalid PostgreSQL catalog JSON")?;
            if values.len() != fields.len() {
                return Err("invalid PostgreSQL catalog JSON".into());
            }
            rows.push(Value::Object(
                fields
                    .iter()
                    .map(|&field| field.to_owned())
                    .zip(values)
                    .collect(),
            ));
        }
        Ok(())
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
            version,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catalog_batches_require_positional_rows_of_the_expected_width() {
        for (category, row) in [
            ("column_batch", r#"{"typeOID":"23","id":"c2_1"}"#),
            ("edge_batch", r#"{"id":"fk"}"#),
            ("column_batch", r#"["c1","r1","x","int",1]"#),
            ("edge_batch", r#"["e1","a","b","reads","catalog",0]"#),
        ] {
            assert_eq!(
                Rows::default().add_json(category, row).unwrap_err(),
                "invalid PostgreSQL catalog JSON"
            );
        }
    }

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
            r#"["c2_1","r2","second","integer",1,"23"]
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
    fn call_types_decode_escapes() {
        let mut rows = Rows::default();
        for row in [
            r#"{"oid":"23","name":"int4","schema":"pg_catalog","visible":true,"stringType":false,"castTarget":true}"#,
            r#"{"oid":"42","name":"quote\"type","schema":"test\u2028schema","visible":false,"stringType":true,"castTarget":false}"#,
        ] {
            rows.add_json("call_type", row).unwrap();
        }
        let capture = rows.finish("db", "stamp", None, &None, &[], 160000);
        assert_eq!(capture.metadata.len(), 2);
        assert!(capture.metadata.iter().all(|(kind, _)| kind == "call_type"));
        assert_eq!(capture.metadata[0].1["oid"], "23");
        assert_eq!(capture.metadata[1].1["name"], "quote\"type");
        assert_eq!(capture.metadata[1].1["schema"], "test\u{2028}schema");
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
        rows.add_json(
            "column_batch",
            r#"["c1_2","r1","x\u2028","integer",2,"23"]"#,
        )
        .unwrap();
        rows.add_json("edge", r#"{"target":"c1_2","source":"c1_2","id":"fk:1:0","provenance":"catalog","kind":"fk","position":1,"constraintId":"k1"}"#).unwrap();
        let capture = rows.finish("db", "2026-01-01T00:00:00Z", None, &None, &[], 160000);
        assert_eq!(capture.snapshot["columns"][0]["typeOID"], "23");
        let snapshot = capture.into_snapshot();
        crate::snapshot::validate(&snapshot).unwrap();
        let output = crate::wire::marshal_snapshot(&snapshot);
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains(concat!(
            r#""columns":[{"id":"c1_2","objectId":"r1","name":"x"#,
            "\u{2028}",
            r#"","type":"integer","position":2}]"#
        )));
        assert!(output.contains(r#""relationships":[{"id":"fk:1:0","source":"c1_2","target":"c1_2","kind":"fk","provenance":"catalog","constraintId":"k1","position":1}]"#));
    }

    fn capture_temp_views(count: usize, projection: &str) -> Capture {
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
    fn views_load_inventory_in_the_initial_query() {
        for (count, sql) in [
            (2, "SELECT 1 AS n"),
            (8, "SELECT 1 AS n"),
            (8, "SELECT DISTINCT 1 AS n"),
            (8, "SELECT DISTINCT ON (1) 1 AS n"),
        ] {
            let capture = capture_temp_views(count, sql);
            assert!(capture.has_inventory("pinned_set_function"));
            assert!(capture.has_inventory("scalar_builtin_function"));
        }
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn index_inventory_is_loaded_when_analysis_requires_it() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url, |name| std::env::var_os(name)).unwrap();
        for (index, inventory) in [("ordinary", false), ("\"quoted.*\"", true)] {
            let mut db = connection::connect(&settings).unwrap();
            db.batch_execute(&format!(
                "CREATE TEMP TABLE indexed (n int);
                 CREATE INDEX {index} ON indexed (n)"
            ))
            .unwrap();
            let row = db
                .query_one(
                    "SELECT nspname::text FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                    &[],
                )
                .unwrap();
            let capture = capture(db, &[row.get(0)], &[], true).unwrap();
            assert_eq!(capture.has_inventory("scalar_builtin_function"), inventory);
        }
    }

    #[test]
    #[ignore = "requires a disposable PostgreSQL database"]
    fn routines_load_inventory_in_the_initial_query() {
        let url = std::env::var("DATABASE_URL").unwrap();
        let settings = connection::settings(&url, |name| std::env::var_os(name)).unwrap();
        for (language, return_type, body) in [
            ("sql", "int", "SELECT $1"),
            ("sql", "int", "SELECT abs($1)"),
            ("sql", "SETOF int", "SELECT $1"),
            ("plpgsql", "int", "BEGIN RETURN $1; END"),
        ] {
            let mut db = connection::connect(&settings).unwrap();
            db.batch_execute(&format!(
                "CREATE TEMP TABLE inventory_test (n int);
                 CREATE FUNCTION pg_temp.inventory_test(int) RETURNS {return_type} LANGUAGE {language} AS '{body}'"
            ))
            .unwrap();
            let row = db
                .query_one(
                    "SELECT nspname::text FROM pg_namespace WHERE oid=pg_my_temp_schema()",
                    &[],
                )
                .unwrap();
            let schema: String = row.get(0);
            let capture = capture(db, &[schema], &[], true).unwrap();
            assert!(capture.has_inventory("routine"));
            assert!(capture.has_inventory("scalar_builtin_function"));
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
        rows.add_json("column_batch", r#"["c2_1","r2","n","integer",1,"23"]"#)
            .unwrap();
        let routine = json!({"id":"f9","schema":"s","name":"f","args":"",
            "language":"sql","returns":"integer","kind":"f","definition":null,"body":"SELECT 2"});
        rows.add_json("routine", &routine.to_string()).unwrap();
        rows.add_json(
            "edge",
            r#"{"id":"uses:r2:f9","source":"r2","target":"f9","provenance":"catalog"}"#,
        )
        .unwrap();
        rows.add_json(
            "edge",
            r#"{"id":"fk:1:2","source":"c2_1","constraintId":"fk:1","position":2}"#,
        )
        .unwrap();
        rows.add_json(
            "edge",
            r#"{"id":"fk:1:1","source":"c2_1","constraintId":"fk:1","position":1}"#,
        )
        .unwrap();
        let result = rows.finish("db", "stamp", None, &None, &[], 160000);
        assert_eq!(
            result.snapshot["objects"][0],
            json!({"id":"f9","schema":"s","name":"f()",
            "kind":"function","detail":"sql returns integer"})
        );
        assert_eq!(
            result.snapshot["objects"][1],
            json!({"id":"r2","schema":"s","name":"v","kind":"view"})
        );
        assert_eq!(result.snapshot["columns"][0]["id"], "c2_1");
        assert_eq!(result.snapshot["columns"][0]["typeOID"], "23");
        assert_eq!(
            result.snapshot["definitions"][0],
            json!({"ownerId":"f9","sql":"SELECT 2"})
        );
        assert_eq!(result.snapshot["relationships"][0]["position"], 1);
        assert_eq!(result.metadata, vec![("routine".into(), routine)]);
        let snapshot = result.into_snapshot();
        assert!(snapshot["columns"][0].get("typeOID").is_none());
        assert_eq!(snapshot["columns"][0]["type"], "integer");
        assert_eq!(snapshot["evidence"][0]["relationshipId"], "uses:r2:f9");
    }
}
