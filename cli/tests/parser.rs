use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn native_worker_accepts_sql_and_pl_and_recovers_from_a_syntax_error() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
        .arg("__native-parser")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for (mode, sql) in [
        ("sql", "SELECT ("),
        ("sql", "SELECT a FROM t"),
        (
            "pl_result",
            "CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$",
        ),
    ] {
        writeln!(input, "{}", json!([mode, 160000, sql])).unwrap();
    }
    writeln!(
        input,
        "{}",
        json!([
            "pl_result",
            160000,
            "CREATE FUNCTION bad() RETURNS int LANGUAGE plpgsql AS $$ BEGIN BOGUS ( ; END $$"
        ])
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!([
            "sql",
            160000,
            format!("SELECT {}1{}", "f(".repeat(96), ")".repeat(96))
        ])
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!([
            "sql",
            190000,
            "DELETE FROM t RETURNING WITH (OLD AS o) o.id"
        ])
    )
    .unwrap();
    writeln!(
        input,
        "{}",
        json!(["sql", 160000, "SELECT 'line\n2 \\ [ ] { }'"])
    )
    .unwrap();
    writeln!(input, "{}", json!(["sql_rejected", 160000, "SELECT ("])).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let lines: Vec<_> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines.len(), 8);
    assert!(lines[1].starts_with(r#"{"version":"#));
    let responses: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert!(responses[0].is_null());
    assert_eq!(
        responses[1]["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"]["ColumnRef"]
            ["fields"][0]["String"]["sval"],
        "a"
    );
    assert!(responses[2]["tree"][0]["PLpgSQL_function"].is_object());
    assert_eq!(responses[7], true);
    assert!(
        responses[3]["error"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(responses[4].is_null());
    assert_eq!(
        responses[5]["stmts"][0]["stmt"]["DeleteStmt"]["returningClause"]["options"][0]["ReturningOption"]
            ["value"],
        "o"
    );
    assert_eq!(
        responses[6]["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"]["A_Const"]
            ["sval"]["sval"],
        "line\n2 \\ [ ] { }"
    );
}

#[test]
fn native_worker_keeps_sql_and_scan_replies_in_order_after_parse_errors() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_postgres-viz"))
        .arg("__native-parser")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let quoted = "SELECT 'é' /* comment */ AS label";
    let modern = "DELETE FROM t RETURNING WITH (OLD AS o) o.id";
    let deep = format!("SELECT {}1{}", "f(".repeat(96), ")".repeat(96));
    for sql in [quoted, modern, &deep, "SELECT ("] {
        writeln!(input, "{}", json!(["sql_scan", 190000, sql])).unwrap();
    }
    let nested = "WITH gone AS (DELETE FROM t RETURNING WITH (OLD AS o) o.id) SELECT * FROM gone";
    writeln!(input, "{}", json!(["sql", 170000, nested])).unwrap();
    writeln!(input, "{}", json!(["scan", 180000, "SELECT 1"])).unwrap();
    writeln!(input, "{}", json!(["sql", 180000, nested])).unwrap();
    writeln!(input, "{}", json!(["sql_scan", 180000, "SELECT 1"])).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let responses: Vec<Value> = serde_json::Deserializer::from_slice(&output.stdout)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(responses.len(), 13);
    let spans: Vec<[usize; 2]> = serde_json::from_value(responses[1].clone()).unwrap();
    assert_eq!(
        spans
            .iter()
            .map(|&[start, end]| &quoted[start..end])
            .collect::<Vec<_>>(),
        ["SELECT", "'é'", "AS", "label"]
    );
    assert_eq!(
        responses[2]["stmts"][0]["stmt"]["DeleteStmt"]["returningClause"]["options"][0]["ReturningOption"]
            ["value"],
        "o"
    );
    assert!(responses[4].is_null());
    assert!(responses[5].is_array());
    assert!(responses[6].is_null());
    assert_eq!(responses[7], json!([[0, 6], [7, 8]]));
    assert!(responses[8].is_null());
    assert_eq!(responses[9], json!([[0, 6], [7, 8]]));
    assert!(responses[10]["stmts"][0]["stmt"]["SelectStmt"].is_object());
    assert!(responses[11]["stmts"][0]["stmt"]["SelectStmt"].is_object());
    assert_eq!(responses[12], json!([[0, 6], [7, 8]]));
}
