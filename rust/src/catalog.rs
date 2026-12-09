use postgres::fallible_iterator::FallibleIterator;
use postgres::types::ToSql;
use postgres::{Error, IsolationLevel};
use serde_json::{Value, json};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};

mod connection;

const CATALOG_SQL: &str = include_str!("../../internal/catalog/catalog.sql");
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

    pub fn has_inventory(&self, category: &str) -> bool {
        self.deferred.groups.contains_key(category)
            || self.metadata.iter().any(|(kind, _)| kind == category)
    }

    pub fn prepare_helper_metadata(&mut self) {
        self.strip_column_types(true);
        for (category, mut group) in self.deferred.groups.drain() {
            let rows = group.rows.take().unwrap_or_else(|| group.decode());
            self.metadata
                .extend(rows.into_iter().map(|row| (category.to_owned(), row)));
        }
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

    pub fn strip_column_types(&mut self, for_helper: bool) {
        for column in self.snapshot["columns"].as_array_mut().unwrap() {
            let column = column.as_object_mut().unwrap();
            if let Some(oid) = column.remove("typeOID")
                && for_helper
            {
                self.metadata
                    .push(("column".into(), json!({"id": column["id"], "typeOID": oid})));
            }
        }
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

fn catalog_query(version: i32) -> String {
    CATALOG_SQL
        .replace(
            "/*NATIVE_ANALYSIS_METADATA*/true",
            "EXISTS (SELECT FROM rels WHERE relkind IN ('v','m'))
             OR EXISTS (SELECT FROM procs WHERE lanname IN ('sql','plpgsql'))
             OR EXISTS (SELECT FROM trg WHERE tgqual IS NOT NULL)
             OR EXISTS (SELECT FROM policies)
             OR EXISTS (SELECT FROM idx)
             OR EXISTS (SELECT FROM cons WHERE contype='x')",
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
) -> Result<Value, String> {
    let settings = connection::settings(conn)?;
    if let Some(option) = connection::compatibility_option(&settings) {
        return crate::analysis::compatible_capture(option, conn, include, exclude, include_fk);
    }
    let db = connection::connect(&settings)?;
    crate::analysis::analyze(capture(db, include, exclude, include_fk)?)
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
    let mut rows = Rows::default();
    {
        let query = catalog_query(version);
        let mut stream = tx
            .query_raw(query.as_str(), params)
            .map_err(stage("cannot query PostgreSQL catalogs"))?;
        while let Some(row) = stream
            .next()
            .map_err(stage("cannot read catalog snapshot"))?
        {
            let category: &str = row.get(0);
            let json: &str = row.get(1);
            rows.add_json(category, json)?;
        }
    }
    tx.commit()
        .map_err(stage("cannot complete catalog snapshot"))?;
    Ok(rows.finish(database, timestamp, identity, include, exclude, version))
}

#[derive(Default)]
struct Rows {
    objects: Vec<Value>,
    columns: Vec<Value>,
    edges: Vec<Value>,
    definitions: Vec<Value>,
    metadata: Vec<(String, Value)>,
    deferred: DeferredMetadata,
}

fn field<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

impl Rows {
    fn add_json(&mut self, category: &str, data: &str) -> Result<(), String> {
        let cold = match category {
            "catalog_overload" => "catalog_overload",
            "call_type" => "call_type",
            "explicit_cast" => "explicit_cast",
            "type_shape" => "type_shape",
            "inherited_row_type" => "inherited_row_type",
            "implicit_row_cast" => "implicit_row_cast",
            "pinned_set_function" => "pinned_set_function",
            "scalar_builtin_function" => "scalar_builtin_function",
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
            "column" => {
                let col = value.as_object().ok_or("invalid catalog column")?;
                if !col.contains_key("typeOID") {
                    return Err("missing catalog column type".into());
                }
                self.columns.push(value);
            }
            "edge" => self.edges.push(value),
            "edge_count" | "column_count" => {
                if let Some(n @ 1..=1_048_576) = value.as_u64() {
                    let dest = if category == "edge_count" {
                        &mut self.edges
                    } else {
                        &mut self.columns
                    };
                    dest.reserve(n as usize);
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
        include: Option<Vec<String>>,
        exclude: Vec<String>,
        version: i32,
    ) -> Capture {
        self.objects
            .sort_by(|a, b| field(a, "id").cmp(field(b, "id")));
        self.columns.sort_by(|a, b| {
            field(a, "objectId")
                .cmp(field(b, "objectId"))
                .then_with(|| a["position"].as_i64().cmp(&b["position"].as_i64()))
        });
        fn edge_order(edge: &Value) -> (&str, i64) {
            (
                edge["constraintId"]
                    .as_str()
                    .unwrap_or_else(|| field(edge, "id")),
                edge["position"].as_i64().unwrap_or(0),
            )
        }
        self.edges.sort_by(|a, b| edge_order(a).cmp(&edge_order(b)));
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
        snapshot["columns"] = Value::Array(self.columns);
        snapshot["relationships"] = Value::Array(self.edges);
        snapshot["definitions"] = Value::Array(self.definitions);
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
        rows.add(
            "column",
            json!({"id":"c2_1","objectId":"r2","name":"n",
            "position":1,"type":"integer","typeOID":"23"}),
        )
        .unwrap();
        let routine = json!({"id":"f9","schema":"s","name":"f","args":"",
            "language":"sql","returns":"integer","kind":"f","definition":null,"body":"SELECT 2"});
        rows.add("routine", routine.clone()).unwrap();
        rows.add(
            "edge",
            json!({"id":"fk:1:2","constraintId":"fk:1","position":2}),
        )
        .unwrap();
        rows.add(
            "edge",
            json!({"id":"fk:1:1","constraintId":"fk:1","position":1}),
        )
        .unwrap();
        let mut result = rows.finish("db", "stamp", None, None, vec![], 160000);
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
        result.strip_column_types(true);
        assert!(result.snapshot["columns"][0].get("typeOID").is_none());
        assert_eq!(
            result.snapshot["definitions"][0],
            json!({"ownerId":"f9","sql":"SELECT 2"})
        );
        assert_eq!(result.snapshot["relationships"][0]["position"], 1);
        assert_eq!(
            result.metadata,
            vec![
                ("routine".into(), routine),
                ("column".into(), json!({"id":"c2_1","typeOID":"23"}))
            ]
        );
    }
}
