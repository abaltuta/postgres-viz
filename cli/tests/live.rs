use postgres::Client;
use postgres_viz_core::connect;
use serde_json::{Value, json};
use std::collections::HashMap;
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

    fn query_one(&mut self, sql: &str) -> postgres::Row {
        self.client.as_mut().unwrap().query_one(sql, &[]).unwrap()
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

// OIDs and evidence numbers vary between databases. Compare complete rows by
// endpoint name, including the full relationship behind each proof.
fn normalize(snapshot: &Value) -> Vec<(&'static str, String)> {
    let mut names = endpoint_names(snapshot);
    let mut records = Vec::new();
    let diagnostics = &snapshot["diagnostics"];
    for warning in rows(diagnostics, "warnings") {
        records.push(("warnings", warning.to_string()));
    }
    for (key, references) in [
        ("objects", &["parentId"][..]),
        ("columns", &["objectId"]),
        ("definitions", &["ownerId"]),
        ("relationships", &["source", "target", "constraintId"]),
        ("evidence", &["ownerId", "relationshipId"]),
        ("unresolved", &["ownerId"]),
    ] {
        let parent = if key == "unresolved" {
            diagnostics
        } else {
            snapshot
        };
        for row in rows(parent, key) {
            let mut item = row.clone();
            let fields = item.as_object_mut().unwrap();
            fields.remove("id");
            for &reference in references {
                if let Some(id) = fields.get_mut(reference) {
                    *id = names[id.as_str().unwrap()].clone();
                }
            }
            if key == "unresolved" {
                let mut ids = Vec::new();
                for id in row["candidateIds"].as_array().into_iter().flatten() {
                    ids.push(&names[id.as_str().unwrap()]);
                }
                ids.sort_by_cached_key(|id| id.to_string());
                item["candidateIds"] = json!(ids);
            }
            records.push((key, item.to_string()));
            if key == "relationships" {
                assert!(names.insert(field(row, "id"), item).is_none());
            }
        }
    }
    records.sort_unstable();
    records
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

fn column_targets(snapshot: &Value, source: Value, kind: &str, provenance: &str) -> Vec<String> {
    let names = endpoint_names(snapshot);
    assert!(
        names.values().any(|name| *name == source),
        "missing {source}"
    );
    let mut targets = Vec::new();
    for edge in rows(snapshot, "relationships") {
        if edge["kind"] == kind
            && edge["provenance"] == provenance
            && names[field(edge, "source")] == source
        {
            let target = &names[field(edge, "target")];
            targets.push(format!(
                "{}.{}.{}",
                target[0][0].as_str().unwrap(),
                target[0][2].as_str().unwrap(),
                target[1].as_str().unwrap()
            ));
        }
    }
    targets.sort_unstable();
    targets
}

fn lineage(snapshot: &Value, schema: &str, view: &str, column: &str) -> Vec<String> {
    column_targets(
        snapshot,
        json!([[schema, "view", view], column]),
        "selects",
        "parsed",
    )
}

fn fixture(name: &str, explicit_not_null: &[(&str, &str, &str)]) {
    let base = if name == "regression" {
        "test/fixtures"
    } else {
        "examples"
    };
    let dir = root().join(base).join(name);
    let golden = format!("{name}.pgviz.json");
    let mut db = Database::new();
    db.sql(&std::fs::read_to_string(dir.join("schema.sql")).unwrap());
    if name == "routines" {
        db.sql(
            "INSERT INTO ledger.accounts VALUES (1,10,'unused');
                INSERT INTO ledger.entries VALUES (1,2.345,'unused');
                CALL ledger.post_deltas(1,NULL);",
        );
        let result = db.query_one(
            "SELECT a.balance::float8, j.previous_balance::float8
             FROM ledger.accounts a JOIN ledger.journal j ON j.account_id=a.id",
        );
        assert_eq!((result.get(0), result.get(1)), (12.35_f64, 10.0_f64));
        db.sql("CALL ledger.post_deltas(1,'ledger.pending');");
        let delta: f64 = db
            .query_one("SELECT delta::float8 FROM ledger.pending")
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
    let want = normalize(&expected);
    let got = normalize(&actual);
    for (a, b) in want.iter().zip(&got) {
        assert_eq!(a, b);
    }
    assert_eq!(want.len(), got.len(), "snapshot row count");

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
            let has_constraint = |snapshot: &Value, name: &str| {
                rows(snapshot, "objects")
                    .iter()
                    .any(|o| o["kind"] == "constraint" && o["name"] == name)
            };
            assert!(!has_constraint(&without_fks, "bins_warehouse_id_fkey"));
            assert!(has_constraint(&without_fks, "bins_pkey"));
            let stock = db.scan(&subset, &["--schema", "stock"]);
            assert!(has_constraint(&stock, "bins_warehouse_id_fkey"));
            // warehouses.address_id references identity.addresses outside the selected schema.
            assert!(has_constraint(&actual, "warehouses_address_id_fkey"));
            assert!(!has_constraint(&stock, "warehouses_address_id_fkey"));
            let filtered = db.scan(&subset, &["--schema", "reporting", "--no-fks"]);
            assert!(
                rows(&filtered, "objects")
                    .iter()
                    .all(|o| o["kind"] != "table" || o["schema"] == "reporting")
            );
            assert!(rows(&filtered, "objects").iter().any(
                |o| o["schema"] == "billing" && field(o, "name").starts_with("invoice_total(")
            ));
            let excluded = db.scan(
                &subset,
                &[
                    "--schema",
                    "reporting",
                    "--exclude-schema",
                    "billing",
                    "--exclude-schema",
                    "reporting",
                ],
            );
            let objects = rows(&excluded, "objects");
            assert!(objects.iter().any(|o| o["schema"] == "reporting"));
            assert!(objects.iter().all(|o| o["schema"] != "billing"));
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
    fixture("simple", &[]);
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn commerce_fixture() {
    fixture("commerce", &[("identity", "tenants", "name")]);
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn routines_fixture() {
    fixture("routines", &[]);
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn regression_fixture() {
    fixture(
        "regression",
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

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn whole_row_predicates() {
    let mut db = Database::new();
    db.sql(
        "
        CREATE TABLE items(id int, price int, note text);
        CREATE TABLE other(x int);
        CREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
        CREATE TRIGGER changed AFTER UPDATE ON items FOR EACH ROW
            WHEN (OLD IS DISTINCT FROM NEW) EXECUTE FUNCTION touch();
        CREATE TRIGGER single_field AFTER UPDATE ON items FOR EACH ROW
            WHEN ((NEW.*).price > 0) EXECUTE FUNCTION touch();
        CREATE POLICY full_row ON items USING (price > 0 AND row_to_json(items.*) IS NOT NULL);
        CREATE POLICY nested ON items USING (EXISTS
            (SELECT FROM (SELECT items.price, items.id) d WHERE row_to_json(d.*) IS NOT NULL));
        CREATE POLICY unrelated ON items USING (EXISTS
            (SELECT FROM other WHERE row_to_json(other.*) IS NOT NULL));
    ",
    );
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("predicates.json"), &[]);
    let targets = |kind, name| {
        let owner = json!(["public", kind, name, ["public", "table", "items"]]);
        column_targets(&snapshot, owner, "reads", "parsed")
    };
    assert_eq!(
        targets("trigger", "changed"),
        ["public.items.id", "public.items.note", "public.items.price"]
    );
    assert_eq!(
        targets("policy", "full_row"),
        ["public.items.id", "public.items.note"]
    );
    assert!(targets("trigger", "single_field").is_empty());
    assert!(targets("policy", "nested").is_empty());
    assert!(targets("policy", "unrelated").is_empty());
}

#[test]
#[ignore = "requires a live PostgreSQL server; run pnpm test:db"]
fn correlated_column_keeps_its_schema_through_a_polymorphic_call() {
    let mut db = Database::new();
    db.sql(
        "CREATE SCHEMA s;
         CREATE SCHEMA t;
         CREATE TYPE s.item AS (x int);
         CREATE TABLE s.feed (payload s.item);
         CREATE TABLE t.feed (payload text);
         CREATE FUNCTION s.echo(anyelement) RETURNS anyelement LANGUAGE sql AS 'SELECT $1';
         CREATE FUNCTION s.pick(s.item) RETURNS int LANGUAGE sql AS 'SELECT ($1).x';
         CREATE FUNCTION s.pick(text) RETURNS int LANGUAGE sql AS 'SELECT 0';
         CREATE FUNCTION s.report() RETURNS SETOF int LANGUAGE sql AS $$
             SELECT (SELECT s.pick(s.echo(s.feed.payload)) FROM t.feed LIMIT 1) FROM s.feed
         $$;",
    );
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("calls.json"), &[]);
    let names = endpoint_names(&snapshot);
    assert!(
        rows(&snapshot, "relationships").iter().any(|edge| {
            edge["kind"] == "calls"
                && names[field(edge, "source")][2] == "report()"
                && names[field(edge, "target")][2] == "pick(s.item)"
        }),
        "{}",
        snapshot["diagnostics"]
    );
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
        assert_eq!(
            lineage(&snapshot, "public", view, column),
            [input],
            "{view}.{column}"
        );
    }
    let page = json!(["public", "matview", "page"]);
    assert!(
        column_targets(&snapshot, json!([page, "amount"]), "selects", "parsed")
            .iter()
            .any(|id| id == "public.items.amount")
    );
    assert!(
        column_targets(&snapshot, page, "selects", "catalog")
            .iter()
            .any(|id| id == "public.items.id")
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
    assert_eq!(scan(), "cannot start parser worker");
    // SqlScan needs both the syntax tree and the token line.
    std::fs::write(&worker, "#!/bin/sh\nread -r request\necho null\n").unwrap();
    std::fs::set_permissions(&worker, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(scan(), "parser worker communication failed");
    std::fs::write(&worker, "#!/bin/sh\nexec sleep 30\n").unwrap();
    let start = std::time::Instant::now();
    assert_eq!(scan(), "parser worker timed out after 5 seconds");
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
    let all = &[
        "public.inputs.doc",
        "public.inputs.id",
        "public.inputs.n",
        "public.inputs.xs",
    ];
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
        ("set_method_test", "dot_method", all),
        ("set_method_test", "indirect_method", all),
    ] {
        assert_eq!(
            lineage(&snapshot, "public", view, column),
            expected,
            "{view}.{column}"
        );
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
    let procedure = json!(["track", "procedure", "sql_log(IN text)"]);
    let inserts = column_targets(&snapshot, procedure, "inserts", "parsed");
    assert!(inserts.iter().any(|id| id == "track.events.Actor 🗺"));
    assert_eq!(
        lineage(&snapshot, "reports", "recent", "person"),
        ["reports.people.id"]
    );
    assert_eq!(
        lineage(&snapshot, "reports", "recent", "happened"),
        ["track.events.when"]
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
        let value: i32 = db.query_one(&format!("SELECT dialect.{signature}")).get(0);
        assert_eq!(value, expected, "{signature} result");
    }
    let dir = tempfile::tempdir().unwrap();
    let snapshot = db.scan(&dir.path().join("modern.json"), &[]);
    assert_eq!(
        snapshot["diagnostics"],
        json!({"warnings": [], "unresolved": []})
    );
    let both = ["public.inputs.cutoff", "public.inputs.doc"];
    assert_eq!(
        lineage(&snapshot, "public", "json_fields", "one"),
        ["public.inputs.doc"]
    );
    assert_eq!(lineage(&snapshot, "public", "json_fields", "two"), both);
    assert_eq!(lineage(&snapshot, "public", "json_rows", "present"), both);
    for (signature, _, _, _) in cases {
        let routine = json!(["dialect", "function", signature]);
        let reads = column_targets(&snapshot, routine, "reads", "parsed");
        assert!(
            reads.iter().any(|id| id == "dialect.orders.total"),
            "{signature}"
        );
    }
}
