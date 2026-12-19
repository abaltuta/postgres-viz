use postgres::Client;
use postgres_viz_core::connect;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

struct Database {
    admin: Client,
    client: Option<Client>,
    name: String,
    url: String,
    major: i32,
}

fn fixture_url(url: &str, name: &str) -> String {
    // The last dbname wins. Keep all other URI bytes intact, including '+' and '%20'.
    let separator = match url.split_once('?') {
        None => "?",
        Some((_, "")) => "",
        Some(_) => "&",
    };
    format!("{url}{separator}dbname={name}")
}

#[test]
fn fixture_urls_preserve_encoded_values_and_override_the_database() {
    let url = "postgresql://localhost/admin?application_name=a+b%20c%2Bd&dbname=one&database=two";
    assert_eq!(fixture_url(url, "fixture"), format!("{url}&dbname=fixture"));
    for url in ["postgres://localhost/admin", "postgres://localhost/admin?"] {
        assert_eq!(
            fixture_url(url, "fixture"),
            "postgres://localhost/admin?dbname=fixture"
        );
    }
}

impl Database {
    fn new() -> Self {
        let url = std::env::var("DATABASE_URL").expect("set DATABASE_URL to a test server");
        assert!(
            url.starts_with("postgresql://") || url.starts_with("postgres://"),
            "DATABASE_URL must be a PostgreSQL URI"
        );
        let mut admin = connect(&url, |name| std::env::var_os(name))
            .expect("connect to fixture administrator database");
        let version: i32 = admin
            .query_one("SELECT current_setting('server_version_num')::int", &[])
            .unwrap()
            .get(0);
        let major = version / 10000;
        if let Ok(requested) = std::env::var("PGVIZ_POSTGRES_MAJOR") {
            assert_eq!(requested, major.to_string());
        }

        let unique = tempfile::Builder::new()
            .prefix("pgviz_test_")
            .tempdir()
            .unwrap();
        let name = unique
            .path()
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        let fixture_url = fixture_url(&url, &name);

        admin
            .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE template0"))
            .expect("create fixture database");
        let mut fixture = Self {
            admin,
            client: None,
            name,
            url: fixture_url,
            major,
        };
        let mut client = connect(&fixture.url, |name| std::env::var_os(name))
            .expect("connect to fixture database");
        let database: String = client
            .query_one("SELECT current_database()", &[])
            .unwrap()
            .get(0);
        assert_eq!(database, fixture.name);
        fixture.client = Some(client);
        fixture
    }

    fn sql(&mut self, sql: &str) {
        self.client.as_mut().unwrap().batch_execute(sql).unwrap();
    }

    fn scan(&self, out: &Path, args: &[&str]) -> Value {
        run(cli()
            .arg("scan")
            .arg("--out")
            .arg(out)
            .args(args)
            .env("DATABASE_URL", &self.url));
        let snapshot = read(out);
        assert_eq!(snapshot["database"], self.name);
        snapshot
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        drop(self.client.take());
        if let Err(error) = self
            .admin
            .batch_execute(&format!("DROP DATABASE {}", self.name))
        {
            if std::thread::panicking() {
                eprintln!("drop fixture database {}: {error}", self.name);
            } else {
                panic!("drop fixture database {}: {error}", self.name);
            }
        }
    }
}

fn cli() -> Command {
    Command::new(
        std::env::var_os("PGVIZ_BINARY")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_postgres-viz").into()),
    )
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{} failed ({}): {}",
        command.get_program().to_string_lossy(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned()
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn rows<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().unwrap()
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap()
}

fn endpoint_names(snapshot: &Value) -> HashMap<&str, Value> {
    let mut names = HashMap::new();
    for object in rows(snapshot, "objects") {
        let key = json!([object["schema"], object["kind"], object["name"]]);
        assert!(names.insert(field(object, "id"), key).is_none());
    }
    for object in rows(snapshot, "objects") {
        if let Some(parent) = object["parentId"].as_str() {
            let parent = names[parent].clone();
            names
                .get_mut(field(object, "id"))
                .unwrap()
                .as_array_mut()
                .unwrap()
                .push(parent);
        }
    }
    for column in rows(snapshot, "columns") {
        let key = json!([names[field(column, "objectId")], column["name"]]);
        assert!(names.insert(field(column, "id"), key).is_none());
    }
    names
}

type Records = BTreeMap<String, usize>;

fn records(values: impl IntoIterator<Item = Value>) -> Records {
    let mut result = Records::new();
    for value in values {
        *result.entry(value.to_string()).or_default() += 1;
    }
    result
}

fn normalize(snapshot: &Value) -> BTreeMap<&str, Records> {
    let names = endpoint_names(snapshot);
    let mut edges = HashMap::new();
    for relationship in rows(snapshot, "relationships") {
        let id = field(relationship, "id");
        let mut row = relationship.clone();
        row.as_object_mut().unwrap().remove("id");
        for key in ["source", "target", "constraintId"] {
            if let Some(value) = row[key].as_str() {
                row[key] = names[value].clone();
            }
        }
        assert!(edges.insert(id, row).is_none());
    }
    BTreeMap::from([
        (
            "objects",
            records(
                rows(snapshot, "objects")
                    .iter()
                    .map(|o| json!([names[field(o, "id")], o["detail"]])),
            ),
        ),
        (
            "columns",
            records(
                rows(snapshot, "columns")
                    .iter()
                    .map(|c| json!([names[field(c, "id")], c["position"], c["type"]])),
            ),
        ),
        (
            "definitions",
            records(
                rows(snapshot, "definitions")
                    .iter()
                    .map(|d| json!([names[field(d, "ownerId")], d["sql"]])),
            ),
        ),
        ("relationships", records(edges.values().cloned())),
        (
            "evidence",
            records(rows(snapshot, "evidence").iter().map(|e| {
                json!([
                    edges[field(e, "relationshipId")],
                    names[field(e, "ownerId")],
                    e["provenance"],
                    e["snippet"],
                    e["start"],
                    e["end"]
                ])
            })),
        ),
        (
            "warnings",
            records(rows(&snapshot["diagnostics"], "warnings").iter().cloned()),
        ),
        (
            "unresolved",
            records(
                rows(&snapshot["diagnostics"], "unresolved")
                    .iter()
                    .map(|d| {
                        let mut candidates: Vec<_> = d["candidateIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|id| names[id.as_str().unwrap()].to_string())
                            .collect();
                        candidates.sort_unstable();
                        json!([
                            names[field(d, "ownerId")],
                            d["identifier"],
                            d["reason"],
                            d["snippet"],
                            candidates
                        ])
                    }),
            ),
        ),
    ])
}

fn compare(category: &str, want: &Records, actual: &Records, allow_extra: bool) {
    let mut differences = Vec::new();
    for (row, count) in want {
        let got = actual.get(row).copied().unwrap_or_default();
        if *count > got {
            differences.push(format!("missing {} x {row}", count - got));
        }
    }
    if !allow_extra {
        for (row, count) in actual {
            let wanted = want.get(row).copied().unwrap_or_default();
            if *count > wanted {
                differences.push(format!("extra {} x {row}", count - wanted));
            }
        }
    }
    assert!(
        differences.is_empty(),
        "{category} ({} differences):\n{}",
        differences.len(),
        differences
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

fn add_not_null_constraints(snapshot: &mut Value, explicit: &[(&str, &str, &str)]) {
    let names = endpoint_names(snapshot);
    let mut columns: Vec<_> = rows(snapshot, "relationships")
        .iter()
        .filter(|e| e["kind"] == "constrains")
        .filter(|e| {
            rows(snapshot, "objects").iter().any(|o| {
                o["id"] == e["source"]
                    && o["detail"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("PRIMARY KEY ("))
            })
        })
        .map(|e| field(e, "target"))
        .collect();
    for &(schema, table, column) in explicit {
        let endpoint = json!([[schema, "table", table], column]);
        columns.push(names.iter().find(|(_, key)| **key == endpoint).unwrap().0);
    }
    let additions: Vec<_> = columns.iter().map(|column| {
        let key = &names[column];
        let column_record = rows(snapshot, "columns").iter()
            .find(|c| c["id"] == **column).unwrap();
        let table = field(column_record, "objectId");
        let id = format!("not-null|{column}");
        let name = format!("{}_{}_not_null", key[0][2].as_str().unwrap(), key[1].as_str().unwrap());
        (
            json!({"id": id, "parentId": table, "schema": key[0][0],
                "kind": "constraint", "name": name, "detail": format!("NOT NULL {}", key[1].as_str().unwrap())}),
            json!({"id": format!("constrains|{id}"), "source": id, "target": column,
                "kind": "constrains", "provenance": "catalog"}),
        )
    }).collect();
    for (object, edge) in additions {
        snapshot["objects"].as_array_mut().unwrap().push(object);
        snapshot["relationships"].as_array_mut().unwrap().push(edge);
    }
}

fn compare_regression(expected: &Value, actual: &Value) {
    // The historical fixture predates exact call locations, whole-row reads,
    // and the dedicated dependency edge for an index INCLUDE column.
    let mut stable = expected.clone();
    let names = endpoint_names(expected);
    let changed_edges: Vec<_> = rows(expected, "relationships")
        .iter()
        .filter(|e| {
            let source = &names[field(e, "source")];
            let target = &names[field(e, "target")];
            e["kind"] == "reads" && source[1] == "index" && target[1] == "payload"
        })
        .map(|e| field(e, "id"))
        .collect();
    assert_eq!(changed_edges.len(), 1);
    let changed_calls = [
        "log_order()",
        "recalculate_totals(report_id uuid)",
        "child_summary",
    ];
    stable["relationships"]
        .as_array_mut()
        .unwrap()
        .retain(|e| !changed_edges.contains(&field(e, "id")));
    stable["evidence"].as_array_mut().unwrap().retain(|e| {
        let edge = field(e, "relationshipId");
        let owner = &names[field(e, "ownerId")];
        !changed_edges.contains(&edge)
            && !(edge.starts_with("calls|") && changed_calls.contains(&owner[2].as_str().unwrap()))
    });
    let want = normalize(&stable);
    let got = normalize(actual);
    for category in ["objects", "columns", "definitions"] {
        compare(category, &want[category], &got[category], false);
    }
    for category in ["relationships", "evidence"] {
        compare(category, &want[category], &got[category], true);
    }
    assert_eq!(
        actual["diagnostics"],
        json!({"warnings": [], "unresolved": []})
    );
    assert_edge(
        actual,
        "public",
        "ambiguous_sum_call()",
        "public",
        "child_sum()",
        "calls",
        "parsed",
    );
    assert_edge(
        actual,
        "public",
        "index_cover_lookup_idx",
        "public",
        "index_cover.payload",
        "depends-on",
        "catalog",
    );
    for column in [
        "id",
        "payroll_report_id",
        "employee_id",
        "payroll_paycode_id",
        "amount",
    ] {
        assert_edge(
            actual,
            "payroll",
            "recalculate_totals(report_id uuid)",
            "payroll",
            &format!("report_entry.{column}"),
            "reads",
            "parsed",
        );
    }
    let names = endpoint_names(actual);
    for column in rows(actual, "columns")
        .iter()
        .filter(|c| names[field(c, "objectId")] == json!(["public", "table", "orders"]))
    {
        assert_edge(
            actual,
            "public",
            "log_order()",
            "public",
            &format!("orders.{}", field(column, "name")),
            "reads",
            "parsed",
        );
    }
}

fn assert_edge(
    snapshot: &Value,
    source_schema: &str,
    source: &str,
    target_schema: &str,
    target: &str,
    kind: &str,
    provenance: &str,
) {
    let names = endpoint_names(snapshot);
    assert!(
        rows(snapshot, "relationships").iter().any(|edge| {
            let matches = |key, schema, name| {
                let endpoint = &names[field(edge, key)];
                if endpoint[0].is_array() {
                    endpoint[0][0] == schema
                        && format!(
                            "{}.{}",
                            endpoint[0][2].as_str().unwrap(),
                            endpoint[1].as_str().unwrap()
                        ) == name
                } else {
                    endpoint[0] == schema && endpoint[2] == name
                }
            };
            edge["kind"] == kind
                && edge["provenance"] == provenance
                && matches("source", source_schema, source)
                && matches("target", target_schema, target)
        }),
        "missing {provenance} {kind} edge from {source_schema}.{source} to {target_schema}.{target}"
    );
}

fn fixture(name: &str, dir: &Path, golden: &str, explicit_not_null: &[(&str, &str, &str)]) {
    let mut db = Database::new();
    db.sql(&std::fs::read_to_string(dir.join("schema.sql")).unwrap());
    if name == "routines" {
        db.sql(
            "INSERT INTO ledger.accounts VALUES (1,10,'unused');
                INSERT INTO ledger.entries VALUES (1,2.345,'unused');
                CALL ledger.post_deltas(1,NULL);",
        );
        let result = db
            .client
            .as_mut()
            .unwrap()
            .query_one(
                "SELECT a.balance::float8, j.previous_balance::float8
                 FROM ledger.accounts a JOIN ledger.journal j ON j.account_id=a.id",
                &[],
            )
            .unwrap();
        assert_eq!((result.get(0), result.get(1)), (12.35_f64, 10.0_f64));
        db.sql("CALL ledger.post_deltas(1,'ledger.pending');");
        let delta: f64 = db
            .client
            .as_mut()
            .unwrap()
            .query_one("SELECT delta::float8 FROM ledger.pending", &[])
            .unwrap()
            .get(0);
        assert_eq!(delta, 2.35);
    }
    let temp = tempfile::tempdir().unwrap();
    let capture = temp.path().join("captured snapshot.pgviz.json");
    let actual = db.scan(&capture, &[]);
    let mut expected = read(&dir.join(golden));
    for field in ["format", "version", "schemas"] {
        assert_eq!(actual[field], expected[field]);
    }
    if db.major >= 18 {
        add_not_null_constraints(&mut expected, explicit_not_null);
    }
    if name == "regression" {
        compare_regression(&expected, &actual);
    } else {
        let want = normalize(&expected);
        let got = normalize(&actual);
        for (category, records) in &want {
            compare(category, records, &got[category], false);
        }
    }

    let export = temp.path().join("structure only.pgviz.json");
    run(cli()
        .arg("export-structure")
        .arg(&capture)
        .arg("--out")
        .arg(&export));
    let structure = read(&export);
    let mut redacted = actual.clone();
    redacted.as_object_mut().unwrap().remove("databaseIdentity");
    for object in redacted["objects"].as_array_mut().unwrap() {
        object.as_object_mut().unwrap().remove("detail");
    }
    redacted["definitions"] = json!([]);
    redacted["evidence"] = json!([]);
    redacted["diagnostics"] = json!({"warnings": [], "unresolved": []});
    assert_eq!(structure, redacted);

    let subset = temp.path().join("subset.pgviz.json");
    match name {
        "simple" => {
            let filtered = db.scan(&subset, &["--schema", "absent", "--no-fks"]);
            assert!(rows(&filtered, "objects").is_empty());
            let excluded = db.scan(&subset, &["--exclude-schema", "ledger"]);
            assert!(rows(&excluded, "objects").is_empty());
        }
        "commerce" => {
            assert!(
                rows(&actual, "relationships")
                    .iter()
                    .any(|e| e["kind"] == "fk")
            );
            let without_fks = db.scan(&subset, &["--no-fks"]);
            assert!(
                rows(&without_fks, "relationships")
                    .iter()
                    .all(|e| e["kind"] != "fk")
            );
            let filtered = db.scan(&subset, &["--schema", "reporting", "--no-fks"]);
            assert!(
                rows(&filtered, "objects")
                    .iter()
                    .all(|o| o["kind"] != "table" || o["schema"] == "reporting")
            );
            assert!(rows(&filtered, "objects").iter().any(
                |o| o["schema"] == "billing" && field(o, "name").starts_with("invoice_total(")
            ));
        }
        _ => {}
    }
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn index_capture_uses_builtin_strpos() {
    let mut db = Database::new();
    db.sql(
        "CREATE SCHEMA app;
         CREATE TABLE public.feed(id int);
         CREATE INDEX feed_id_idx ON public.feed(id);
         CREATE FUNCTION app.strpos(text, text) RETURNS int LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'shadow strpos should not run'; END $$;",
    );
    let name = &db.name;
    db.sql(&format!(
        "ALTER DATABASE {name} SET search_path = app, pg_catalog, public"
    ));
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("snapshot.json"), &["--schema", "public"]);
    assert!(
        rows(&snapshot, "objects")
            .iter()
            .any(|object| { object["name"] == "feed_id_idx" && object["kind"] == "index" })
    );
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn simple_fixture() {
    fixture(
        "simple",
        &root().join("examples/simple"),
        "simple.pgviz.json",
        &[],
    );
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn commerce_fixture() {
    fixture(
        "commerce",
        &root().join("examples/commerce"),
        "commerce.pgviz.json",
        &[("identity", "tenants", "name")],
    );
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn routines_fixture() {
    fixture(
        "routines",
        &root().join("examples/routines"),
        "routines.pgviz.json",
        &[],
    );
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn regression_fixture() {
    fixture(
        "regression",
        &root().join("test/fixtures/regression"),
        "expected.pgviz.json",
        &[
            ("public", "customers", "name"),
            ("public", "orders", "customer_id"),
            ("public", "orders", "total"),
            ("payroll", "paycode", "paycode_type"),
            ("payroll", "paycode", "currency"),
            ("payroll", "report_entry", "payroll_report_id"),
            ("payroll", "report_entry", "employee_id"),
            ("payroll", "report_entry", "amount"),
        ],
    );
}

fn assert_lineage(snapshot: &Value, schema: &str, view: &str, column: &str, expected: &[&str]) {
    let names = endpoint_names(snapshot);
    let source = json!([[schema, "view", view], column]);
    assert!(names.values().any(|name| *name == source));
    let mut actual: Vec<_> = rows(snapshot, "relationships")
        .iter()
        .filter(|e| {
            e["kind"] == "selects"
                && e["provenance"] == "parsed"
                && names[field(e, "source")] == source
        })
        .map(|e| {
            let target = &names[field(e, "target")];
            format!(
                "{}.{}.{}",
                target[0][0].as_str().unwrap(),
                target[0][2].as_str().unwrap(),
                target[1].as_str().unwrap()
            )
        })
        .collect();
    actual.sort_unstable();
    assert_eq!(actual, expected, "{schema}.{view}.{column} lineage");
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn mixed_view_lineage_and_evidence() {
    let mut db = Database::new();
    let dir = tempfile::tempdir().unwrap();
    db.sql("CREATE TABLE items (id int, amount int); CREATE TABLE allowed (id int)");
    let tables = db.scan(&dir.path().join("tables.json"), &[]);
    assert!(rows(&tables, "definitions").is_empty());
    assert!(rows(&tables, "evidence").is_empty());

    db.sql(
        "
        CREATE VIEW direct AS SELECT id AS key FROM items;
        CREATE MATERIALIZED VIEW page AS
            SELECT amount FROM items ORDER BY amount DESC, id LIMIT 5 OFFSET 2;
        CREATE VIEW unique_ids AS SELECT DISTINCT id FROM items;
        CREATE VIEW latest AS SELECT DISTINCT ON (id) amount FROM items ORDER BY id, amount DESC;
        CREATE VIEW totals AS
            WITH matched AS (SELECT i.amount FROM items i JOIN allowed a ON i.id = a.id)
            SELECT sum(amount) AS total FROM matched;
        CREATE FUNCTION item_ids() RETURNS SETOF int LANGUAGE sql AS 'SELECT id FROM public.items';
    ",
    );
    let snapshot = db.scan(&dir.path().join("mixed.json"), &[]);
    for (view, column, input) in [
        ("direct", "key", "public.items.id"),
        ("unique_ids", "id", "public.items.id"),
        ("latest", "amount", "public.items.amount"),
        ("totals", "total", "public.items.amount"),
    ] {
        assert_lineage(&snapshot, "public", view, column, &[input]);
    }
    assert_edge(
        &snapshot,
        "public",
        "page.amount",
        "public",
        "items.amount",
        "selects",
        "parsed",
    );
    assert_edge(
        &snapshot, "public", "page", "public", "items.id", "selects", "catalog",
    );
    let names = endpoint_names(&snapshot);
    let page = rows(&snapshot, "definitions")
        .iter()
        .find(|d| names[field(d, "ownerId")] == json!(["public", "matview", "page"]))
        .unwrap();
    let sql = field(page, "sql")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        sql.contains("ORDER BY amount DESC, id")
            && sql.contains("LIMIT 5")
            && sql.contains("OFFSET 2"),
        "{sql}"
    );
    let evidence = rows(&snapshot, "evidence");
    for (index, proof) in evidence.iter().enumerate() {
        assert_eq!(proof["id"], format!("e{index}"));
    }
    assert_eq!(names[field(&evidence[0], "ownerId")][1], "function");
    assert!(evidence.iter().any(|e| e["ownerId"] == page["ownerId"]
        && e["provenance"] == "parsed"
        && field(e, "snippet").contains("ORDER BY")));
}

#[cfg(unix)]
#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn simple_views_propagate_worker_failure_and_timeout() {
    use std::os::unix::fs::PermissionsExt;

    let mut db = Database::new();
    db.sql("CREATE VIEW simple AS SELECT 1 AS n");
    let dir = tempfile::tempdir().unwrap();
    let worker = dir.path().join("worker");
    let scan = || {
        let client = connect(&db.url, |name| std::env::var_os(name)).unwrap();
        postgres_viz_core::scan(client, &[], &[], true, &worker).unwrap_err()
    };
    assert_eq!(scan(), "this capture requires unsupported SQL analysis");
    std::fs::write(&worker, "#!/bin/sh\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
    let start = std::time::Instant::now();
    assert_eq!(scan(), "this capture requires unsupported SQL analysis");
    assert!((5..30).contains(&start.elapsed().as_secs()));
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn cardinality_lineage() {
    let mut db = Database::new();
    db.sql(include_str!("../../core/bench/cardinality.sql"));
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("cardinality.json"), &[]);
    let n: &[&str] = &["public.inputs.n"];
    for (view, column, expected) in [
        ("exists_test", "ranged", n),
        ("exists_test", "target", n),
        ("exists_test", "aggregated", &[]),
        ("exists_test", "derived", n),
        ("exists_test", "withq", n),
        ("exists_test", "arrays", &["public.inputs.xs"]),
        (
            "exists_test",
            "sorted_array",
            &["public.inputs.id", "public.inputs.n"],
        ),
        ("nullable_test", "preserved", &[]),
        ("nullable_test", "filtered", n),
        ("nullable_test", "offset_rows", n),
        ("ties_test", "tied", n),
        ("distinct_on_test", "distinct_rank", n),
        ("distinct_on_test", "no_offset", &[]),
        (
            "set_method_test",
            "dot_method",
            &[
                "public.inputs.doc",
                "public.inputs.id",
                "public.inputs.n",
                "public.inputs.xs",
            ],
        ),
        (
            "set_method_test",
            "indirect_method",
            &[
                "public.inputs.doc",
                "public.inputs.id",
                "public.inputs.n",
                "public.inputs.xs",
            ],
        ),
    ] {
        assert_lineage(&snapshot, "public", view, column, expected);
    }
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn routines_and_unicode_lineage() {
    let mut db = Database::new();
    db.sql(include_str!("../../core/bench/routines.sql"));
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("routines.json"), &[]);
    assert_eq!(
        snapshot["diagnostics"],
        json!({"warnings": [], "unresolved": []})
    );
    assert_edge(
        &snapshot,
        "track",
        "sql_log(IN text)",
        "track",
        "events.Actor 🗺",
        "inserts",
        "parsed",
    );
    assert_lineage(
        &snapshot,
        "reports",
        "recent",
        "person",
        &["reports.people.id"],
    );
    assert_lineage(
        &snapshot,
        "reports",
        "recent",
        "happened",
        &["track.events.when"],
    );
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn modern_postgres_lineage() {
    let mut db = Database::new();
    if db.major < 17 {
        eprintln!("JSON_TABLE lineage requires PostgreSQL 17 or newer");
        return;
    }
    db.sql(include_str!("../../core/bench/json-table.sql"));
    db.sql(
        "CREATE SCHEMA dialect;
            CREATE TABLE dialect.orders(id int PRIMARY KEY, total int);
            INSERT INTO dialect.orders VALUES (1, 10), (2, 20);",
    );
    let mut cases = Vec::new();
    if db.major >= 18 {
        cases.extend([
            (
                "price_change()",
                "sql",
                "UPDATE dialect.orders SET total=15 WHERE id=1
                RETURNING WITH (OLD AS prior, NEW AS current_row) current_row.total - prior.total",
                5,
            ),
            (
                "pl_price_change()",
                "plpgsql",
                "BEGIN
                RETURN QUERY UPDATE dialect.orders SET total=total+1 WHERE id=1
                RETURNING WITH (OLD AS p, NEW AS n) n.total-p.total;
                END",
                1,
            ),
        ]);
    }
    if db.major >= 19 {
        cases.push((
            "existing_price()",
            "sql",
            "INSERT INTO dialect.orders VALUES (2,99)
            ON CONFLICT (id) DO SELECT RETURNING total",
            20,
        ));
    }
    for &(signature, language, body, expected) in &cases {
        db.sql(&format!("CREATE FUNCTION dialect.{signature} RETURNS SETOF int LANGUAGE {language} AS $$ {body} $$"));
        let value: i32 = db
            .client
            .as_mut()
            .unwrap()
            .query_one(&format!("SELECT dialect.{signature}"), &[])
            .unwrap()
            .get(0);
        assert_eq!(value, expected, "{signature} result");
    }
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("modern.json"), &[]);
    assert_eq!(
        snapshot["diagnostics"],
        json!({"warnings": [], "unresolved": []})
    );
    assert_lineage(
        &snapshot,
        "public",
        "json_fields",
        "one",
        &["public.inputs.doc"],
    );
    assert_lineage(
        &snapshot,
        "public",
        "json_fields",
        "two",
        &["public.inputs.cutoff", "public.inputs.doc"],
    );
    assert_lineage(
        &snapshot,
        "public",
        "json_rows",
        "present",
        &["public.inputs.cutoff", "public.inputs.doc"],
    );
    for (signature, _, _, _) in cases {
        assert_edge(
            &snapshot,
            "dialect",
            signature,
            "dialect",
            "orders.total",
            "reads",
            "parsed",
        );
    }
}
