use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
const FILE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../examples/commerce/commerce.pgviz.json"
);
const SQL:&str="ALTER TABLE billing.invoices ALTER COLUMN total TYPE integer USING total::integer;
CREATE OR REPLACE FUNCTION billing.net(numeric) RETURNS numeric LANGUAGE sql IMMUTABLE RETURN round($1, 0);";
fn run(args: &[&str], input: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}
fn review(sql: &str) -> Value {
    let out = run(&["review", "--file", FILE, "--json", "-"], sql);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn migration_limit_is_checked_before_decoding_a_split_character() {
    let sql = format!(
        "--{}é",
        "a".repeat(postgres_viz_core::snapshot::MAX_MIGRATION_BYTES - 2)
    );
    let out = run(&["review", "--file", FILE, "-"], &sql);
    assert!(!out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr).trim(),
        "postgres-viz: Migration exceeds 1 MiB"
    );
}

#[test]
fn offline_queries_distinguish_missing_worker_from_invalid_sql() {
    let bytes = std::fs::read(FILE).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let worker = dir.path().join("missing");
    let query = postgres_viz_core::snapshot::read_query(&bytes, &worker).unwrap();
    assert!(query.find("invoices").is_ok());
    assert_eq!(query.review(SQL).unwrap_err(), "cannot start parser worker");
    assert_eq!(
        query
            .refs(r#"billing.U&"invoices".total"#, true, "incoming", 1, true)
            .unwrap_err(),
        "cannot start parser worker"
    );
}

#[test]
fn modifiers_affect_display_but_not_function_identity() {
    let report = review(
        "CREATE OR REPLACE FUNCTION billing.net(x numeric(12,2)) RETURNS numeric LANGUAGE sql RETURN x; ALTER TABLE billing.invoices ALTER COLUMN total TYPE numeric(12,2), ALTER COLUMN paid TYPE timestamptz(3);",
    );
    assert_eq!(report["partial"], false);
    assert_eq!(
        report["changes"][0]["target"]["name"],
        "billing.net(numeric)"
    );
    assert_eq!(report["changes"][1]["after"], "numeric(12,2)");
    assert_eq!(report["changes"][2]["after"], "timestamp(3) with time zone");
}

#[test]
fn interval_masks_are_not_reported_as_precision() {
    let report =
        review("ALTER TABLE billing.invoices ALTER COLUMN total TYPE interval day to second(2);");
    assert_eq!(report["partial"], true);
    assert_eq!(report["changes"], json!([]));
    assert!(
        report["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("interval")
    );
}

#[test]
fn snapshot_diagnostics_do_not_consume_action_budget() {
    let mut snapshot: Value = serde_json::from_slice(&std::fs::read(FILE).unwrap()).unwrap();
    snapshot["diagnostics"]["warnings"] = json!(["test warning"]);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("snapshot.json");
    std::fs::write(&file, snapshot.to_string()).unwrap();
    let args = ["review", "--file", file.to_str().unwrap(), "--json", "-"];
    let sql = "SELECT 1;".repeat(256);
    let out = run(&args, &sql);
    assert!(out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["issues"].as_array().unwrap().len(), 257);
    assert!(!run(&args, &(sql + "SELECT 1;")).status.success());
}

#[test]
fn affected_paths_and_coverage() {
    let report = review(SQL);
    assert_eq!(report, review(SQL));
    assert_eq!(report["partial"], false);
    let changes = &report["changes"];
    assert_eq!(changes[0]["target"]["name"], "billing.invoices.total");
    assert_eq!(changes[0]["before"], "numeric");
    assert_eq!(changes[0]["after"], "integer");
    assert_eq!(changes[1]["target"]["name"], "billing.net(numeric)");
    for i in [0, 1] {
        let rows = changes[i]["affected"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|r| r["name"] == "billing.invoice_open_amount" && r["depth"] == 1)
        );
        assert!(
            rows.iter()
                .any(|r| r["name"] == "reporting.receivables" && r["depth"] == 3)
        );
        assert!(!rows.iter().any(|r| r["name"] == "billing.net(integer)"));
    }
    let mixed = review(
        r#"ALTER TABLE billing.invoices ALTER COLUMN "Internal.Note" TYPE bigint, DROP COLUMN paid; SELECT 1; ALTER TABLE invoices ALTER COLUMN total TYPE text;"#,
    );
    assert_eq!(mixed["partial"], true);
    assert_eq!(mixed["changes"][0]["before"], "text");
    assert_eq!(mixed["changes"].as_array().unwrap().len(), 2);
    assert_eq!(mixed["issues"].as_array().unwrap().len(), 2);
    let invalid = run(&["review", "--file", FILE, "-"], "ALTER TABLE");
    assert!(!invalid.status.success());
    assert_eq!(
        String::from_utf8_lossy(&invalid.stderr).trim(),
        "postgres-viz: Could not parse migration SQL"
    );
}
#[test]
fn review_distinguishes_blockers_and_conservative_paths() {
    let report = review(SQL);
    let rows = report["changes"][0]["affected"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|r| r["name"] == name).unwrap();
    assert_eq!(
        row("billing.invoices.balance")["effect"],
        "potential_blocker"
    );
    assert_eq!(
        row("billing.invoice_total(bigint, bigint)")["effect"],
        "potential_blocker"
    );
    assert_eq!(row("reporting.receivables")["possible"], true);
    assert!(
        row("reporting.receivables")["relationship"]["targetName"]
            .as_str()
            .unwrap()
            .starts_with("reporting.open_invoices.")
    );
    let report = review(
        "CREATE OR REPLACE FUNCTION billing.net(x integer) RETURNS integer LANGUAGE sql AS $$SELECT x;$$; DROP VIEW reporting.open_invoices; DROP TABLE billing.invoices;",
    );
    assert_eq!(
        report["changes"][0]["target"]["name"],
        "billing.net(integer)"
    );
    assert_eq!(report["changes"][0]["affected"], json!([]));
    assert_eq!(report["changes"][1]["operation"], "drop_view");
    assert_eq!(report["changes"][2]["operation"], "drop_table");
    assert_eq!(
        review("CREATE OR REPLACE FUNCTION billing.net(text) RETURNS text LANGUAGE sql RETURN $1;")
            ["partial"],
        true
    );
}

#[test]
fn cycles_and_row_order_do_not_change_shortest_paths() {
    let mut snapshot: Value = serde_json::from_slice(&std::fs::read(FILE).unwrap()).unwrap();
    let sql = "CREATE OR REPLACE FUNCTION billing.net(numeric) RETURNS numeric LANGUAGE sql RETURN round($1, 0);";
    let original = review(sql);
    let root = &original["changes"][0]["target"]["id"];
    let caller = &original["changes"][0]["affected"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "function")
        .unwrap()["id"];
    snapshot["relationships"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id":"call-cycle","source":root,"target":caller,"kind":"calls","provenance":"catalog"
        }));
    for key in ["objects", "columns", "relationships"] {
        snapshot[key].as_array_mut().unwrap().reverse();
    }
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), snapshot.to_string()).unwrap();
    let out = run(
        &[
            "review",
            "--file",
            file.path().to_str().unwrap(),
            "--json",
            "-",
        ],
        sql,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let reversed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(original["snapshotSha256"], reversed["snapshotSha256"]);
    assert_eq!(original["changes"], reversed["changes"]);
}

#[test]
fn text_review_identifies_each_action_in_a_statement() {
    let sql = "ALTER TABLE billing.invoices DROP COLUMN missing, DROP COLUMN paid; SELECT 1;";
    let out = run(&["review", "--file", FILE, "-"], sql);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("! Statement 1, action 1"));
    assert!(text.contains("Statement 1, action 2  drop_column"));
    assert!(text.contains("! Statement 2, action 1"));
}

#[test]
fn mcp_accepts_json_escapes_up_to_the_decoded_sql_limit() {
    let sql = "DROP VIEW reporting.open_invoices;";
    let padding = postgres_viz_core::snapshot::MAX_MIGRATION_BYTES - sql.len();
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"name":"review_migration","arguments":{"sql":sql}}});
    let line = request
        .to_string()
        .replace(sql, &format!("{sql}{}", r"\u0020".repeat(padding)));
    let out = run(&["mcp", "--file", FILE], &line);
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(response["id"], 1, "{response}");
    assert_eq!(response["result"]["structuredContent"], review(sql));
}

#[test]
fn mcp_matches_cli() {
    let messages = [
        json!({"id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"method":"notifications/initialized"}),
        json!({"id":2,"method":"tools/list"}),
        json!({"id":3,"method":"tools/call","params":{"name":"review_migration","arguments":{"sql":SQL}}}),
        json!({"id":4,"method":"tools/call","params":{"name":"review_migration","arguments":{"sql":SQL,"file":"/other"}}}),
    ];
    let input = messages
        .into_iter()
        .map(|mut m| {
            m["jsonrpc"] = json!("2.0");
            format!("{m}\n")
        })
        .collect::<String>();
    let out = run(&["mcp", "--file", FILE], &input);
    assert!(out.status.success());
    let responses: Vec<Value> = serde_json::Deserializer::from_slice(&out.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(responses.len(), 4);
    assert_eq!(
        responses[1]["result"]["tools"][0]["name"],
        "review_migration"
    );
    let result = &responses[2]["result"];
    let expected = review(SQL);
    assert_eq!(result["structuredContent"], expected);
    assert_eq!(result["content"][0]["text"], expected.to_string());
    assert!(responses[3]["error"].is_object() || responses[3]["result"]["isError"] == true);
}
