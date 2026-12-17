//! Run the release test with --ignored --nocapture. Set PROJECTION_OUTPUT to
//! an existing directory to compare every relationship and proof across builds.
use super::*;
use std::{hint::black_box, time::Instant};

fn fixture(case: &str, width: usize) -> Capture {
    let mut columns = Vec::new();
    let mut relationships = Vec::new();
    let mut expressions = Vec::new();
    for i in 1..=width {
        let name = match case {
            "ascii" => format!("monthly_account_balance_{i}"),
            "delta" => format!("preț_{i}"),
            "emoji" => format!("📊_monthly_balance_{i}"),
            "cjk" => format!("毎月の口座残高_{i}"),
            _ => format!("sold_lunar_clienți_{i}"),
        };
        let column = match case {
            "ascii" => name.clone(),
            _ => format!(r#""{name}""#),
        };
        let expr = match case {
            "cast" => format!("{column}::numeric"),
            "alias" => format!("{column} AS amount_{i}"),
            "tax" => format!("{column} * 1.19 AS t{i}"),
            "compare" => format!("{column} > 0 AS p{i}"),
            "delta" => format!(r#"{column} - "preț_1" AS d{i}"#),
            "qualified" => format!("ledger.{column}"),
            "schema" => format!("sales.ledger.{column}"),
            "nested" => format!("({column} + 1) / 2 AS n{i}"),
            _ => column,
        };
        expressions.push(expr);
        columns.push(json!({"id":format!("c{i}"),"objectId":"r","name":name,"position":i}));
        relationships.push(
            json!({"source":"v","target":format!("c{i}"),"kind":"selects","provenance":"catalog"}),
        );
    }
    for i in 1..=width {
        columns.push(json!({"id":format!("out{i}"),"objectId":"v","name":format!("result_{i}"),"position":i}));
    }
    let distinct = if case == "distinct" { "DISTINCT " } else { "" };
    let suffix = match case {
        "filter" => r#" WHERE "sold_lunar_clienți_1" > 0"#,
        _ => "",
    };
    let separator = if case == "multiline" { ",\n " } else { ", " };
    let projection = expressions.join(separator);
    let sql = format!("SELECT {distinct}{projection} FROM sales.ledger{suffix};");
    Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({"objects":[{"id":"r","schema":"sales","name":"ledger","kind":"table"},
            {"id":"v","schema":"sales","name":"summary","kind":"view"}],
            "columns":columns,"relationships":relationships,"definitions":[{"ownerId":"v","sql":sql}]}),
    }
}

#[test]
#[ignore = "release projection benchmark"]
fn projection_workloads() {
    let width = std::env::var("PROJECTION_WIDTH").map_or(1400, |w| w.parse().unwrap());
    for case in [
        "ascii",
        "multiline",
        "emoji",
        "cjk",
        "cast",
        "alias",
        "tax",
        "compare",
        "qualified",
        "schema",
        "nested",
        "distinct",
        "filter",
        "delta",
    ] {
        let input = fixture(case, width);
        let start = Instant::now();
        let (edges, proofs) = analyze(black_box(&input)).unwrap();
        let elapsed = start.elapsed();
        let references = if case == "delta" { 2 * width } else { width };
        assert_eq!(edges.len(), references - usize::from(case == "delta"));
        assert_eq!(proofs.len(), references + usize::from(case == "filter"));
        println!("bench {case} {}", elapsed.as_nanos());
        if let Some(dir) = std::env::var_os("PROJECTION_OUTPUT") {
            let rows = (
                edges.into_values().collect::<Vec<_>>(),
                proofs.into_values().collect::<Vec<_>>(),
            );
            std::fs::write(
                std::path::Path::new(&dir).join(case),
                serde_json::to_vec(&rows).unwrap(),
            )
            .unwrap();
        }
    }
}
