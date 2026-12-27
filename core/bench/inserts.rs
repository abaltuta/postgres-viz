//! cargo test --release --locked -p postgres-viz-core insert_workloads -- --ignored --nocapture
//! INSERT_WIDTH sets column count. INSERT_OUTPUT optionally saves all edges and proofs.
use super::*;
use std::{hint::black_box, time::Instant};

fn fixture(case: &str, width: usize) -> Capture {
    let mut columns = Vec::new();
    let mut targets = Vec::new();
    let mut values = Vec::new();
    let mut relationships = Vec::new();
    for i in 1..=width {
        let name = match case {
            "quoted" => format!("Field \"{i}\""),
            "unicode" => format!("売上金額_{i}"),
            "supplementary" => format!("𐐀_metric_{i}"),
            "padded" => format!("annual_accounting_period_{i}"),
            _ => format!("field_{i}"),
        };
        let target = match case {
            "quoted" | "unicode" | "supplementary" => format!("\"{}\"", name.replace('"', "\"\"")),
            _ => name.clone(),
        };
        columns.push(json!({"id":format!("c{i}"),"objectId":"r","name":name,"position":i}));
        targets.push(target);
        values.push(match case {
            "parameter" => "$1".to_owned(),
            "nullable" if i % 2 == 0 => "NULL".to_owned(),
            "timestamp" => "CURRENT_TIMESTAMP".to_owned(),
            "flags" => (i % 2 == 0).to_string(),
            "strings" => format!("'item {i}''s value'"),
            _ => i.to_string(),
        });
        if case == "existing" {
            relationships.push(json!({"id":format!("inserts|p|c{i}"),"source":"p","target":format!("c{i}"),"kind":"inserts","provenance":"catalog"}));
        }
    }
    let separator = match case {
        "compact" => ",",
        "multiline" => ",\n  ",
        "padded" => ",\t  ",
        _ => ", ",
    };
    let statement = format!(
        "INSERT INTO s.events({}) VALUES ({})",
        targets.join(separator),
        values.join(separator)
    );
    let (language, body) = if case == "plpgsql" {
        ("plpgsql", format!("BEGIN\n  {statement};\nEND;"))
    } else {
        ("sql", format!("{statement};"))
    };
    let definition =
        format!("CREATE PROCEDURE s.record(bigint) LANGUAGE {language} AS $$ {body} $$");
    Capture {
        version: 160000,
        metadata: vec![(
            "routine".into(),
            json!({
                "id":"p","kind":"p","argRelations":[""],"argTypes":["20"],"inputCount":1,
                "returnType":"2278","language":language,"body":body,"definition":definition,"hasSQLBody":false
            }),
        )],
        snapshot: json!({"objects":[{"id":"r","schema":"s","name":"events","kind":"table"},
            {"id":"p","schema":"s","name":"record","kind":"procedure"}],
            "columns":columns,"relationships":relationships,"evidence":[]}),
    }
}

#[test]
#[ignore = "release routine benchmark"]
fn insert_workloads() {
    let width = std::env::var("INSERT_WIDTH").map_or(800, |w| w.parse().unwrap());
    for case in [
        "plain",
        "compact",
        "multiline",
        "parameter",
        "nullable",
        "timestamp",
        "flags",
        "strings",
        "quoted",
        "unicode",
        "supplementary",
        "padded",
        "existing",
        "plpgsql",
    ] {
        let input = fixture(case, width);
        let start = Instant::now();
        let result = analyze(
            &query::Catalog::new(black_box(&input)),
            &mut Parser::for_test(),
        )
        .unwrap();
        let elapsed = start.elapsed();
        assert_eq!(
            result.edges.len(),
            if case == "existing" { 0 } else { width }
        );
        assert_eq!(result.proofs.len(), width);
        println!("bench {case} {}", elapsed.as_nanos());
        if let Some(dir) = std::env::var_os("INSERT_OUTPUT") {
            std::fs::write(
                std::path::Path::new(&dir).join(case),
                serde_json::to_vec(&(result.edges, result.proofs)).unwrap(),
            )
            .unwrap();
        }
    }
}
