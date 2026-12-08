use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn native_worker_accepts_sql_and_pl_and_recovers_from_a_syntax_error() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_postgres-viz-rs"))
        .arg("__native-parser")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for (pl, sql) in [
        (false, "SELECT ("),
        (false, "SELECT a FROM t"),
        (
            true,
            "CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS $$ BEGIN RETURN 1; END $$",
        ),
    ] {
        writeln!(input, "{}", json!([pl, sql])).unwrap();
    }
    writeln!(
        input,
        "{}",
        json!([
            "pl_result",
            "CREATE FUNCTION bad() RETURNS int LANGUAGE plpgsql AS $$ BEGIN BOGUS ( ; END $$"
        ])
    )
    .unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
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
    assert!(responses[2][0]["PLpgSQL_function"].is_object());
    assert!(
        responses[3]["error"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}
