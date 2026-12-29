//! PL_TABLES=512 PL_ROUTINES=64 cargo test --release --locked -p postgres-viz-core scoped_workloads -- --ignored --nocapture
//! PL_OUTPUT optionally saves all analysis results in an existing directory.
use super::super::{Parser, analyze, query, tests::fixture};
use serde_json::json;
use std::{hint::black_box, time::Instant};

#[test]
#[ignore = "release PL/pgSQL benchmark"]
fn scoped_workloads() {
    let tables = std::env::var("PL_TABLES").map_or(512, |s| s.parse::<usize>().unwrap());
    let routines = std::env::var("PL_ROUTINES").map_or(64, |s| s.parse::<usize>().unwrap());
    assert!(tables >= 2 && routines > 0);
    let fields = (1..=16)
        .map(|i| format!("v{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    for (case, select) in [
        ("copy", "SELECT * FROM src"),
        ("filter", "SELECT * FROM src WHERE v1 > $1"),
        ("distinct", "SELECT DISTINCT * FROM src"),
        ("ordered", "SELECT * FROM src ORDER BY v1"),
        ("limit", "SELECT * FROM src LIMIT 10"),
        ("union", "SELECT * FROM src UNION ALL SELECT * FROM src"),
        ("join", "SELECT a.* FROM src a JOIN src b ON a.v1 = b.v2"),
        (
            "exists",
            "SELECT * FROM src WHERE EXISTS (SELECT 1 FROM src b WHERE b.v2 = src.v1)",
        ),
        ("subquery", "SELECT * FROM (SELECT * FROM src) q"),
        ("range", "SELECT * FROM src WHERE v1 BETWEEN v2 AND v3"),
        ("group", "SELECT * FROM src GROUP BY FIELDS"),
        (
            "math",
            "SELECT v1 + v2, v2, v3, v4, v5, v6, v7, v8, v9, v10, v11, v12, v13, v14, v15, v16 FROM src",
        ),
        (
            "returning",
            "SELECT * FROM src LIMIT 1 RETURNING v1 INTO result",
        ),
        ("simple", "SELECT * FROM src"),
    ] {
        let mut cap = fixture("plpgsql", "");
        let (_, template) = cap.metadata.pop().unwrap();
        let mut objects = Vec::new();
        let mut columns = Vec::new();
        for i in 0..tables {
            let id = format!("r{i}");
            objects.push(json!({"id":id,"schema":"s","name":format!("ledger_{i}"),"kind":"table"}));
            for j in 1..=16 {
                columns.push(json!({"id":format!("c{i}_{j}"), "objectId":id, "name":format!("v{j}"), "position":j}));
            }
        }
        cap.snapshot["objects"] = objects.into();
        cap.snapshot["columns"] = columns.into();
        for i in 0..routines {
            let source = i * tables / routines;
            let target = (source + tables / 2) % tables;
            let query = select.replace("FIELDS", &fields);
            let body = if case == "simple" {
                format!("BEGIN PERFORM v1 FROM s.ledger_{source}; END")
            } else {
                format!(
                    "DECLARE result bigint; BEGIN WITH src AS (SELECT {fields} FROM s.ledger_{source}) INSERT INTO s.ledger_{target}({fields}) {query}; END"
                )
            };
            let mut r = template.clone();
            r["id"] = format!("p{i}").into();
            r["definition"] =
                format!("CREATE PROCEDURE s.copy_{i}(bigint) LANGUAGE plpgsql AS $$ {body} $$")
                    .into();
            r["body"] = body.into();
            cap.metadata.push(("routine".into(), r));
        }
        let start = Instant::now();
        let result = analyze(
            &query::Catalog::new(black_box(&cap)),
            &mut Parser::for_test(),
        )
        .unwrap_or_else(|| panic!("{case}"));
        let elapsed = start.elapsed();
        assert_eq!(result.fallbacks, 0, "{case}");
        assert!(
            result.edges.len() >= routines * if case == "simple" { 1 } else { 32 },
            "{case} {}",
            result.edges.len()
        );
        assert!(result.proofs.len() >= routines, "{case}");
        println!("bench {case} {}", elapsed.as_nanos());
        if let Some(dir) = std::env::var_os("PL_OUTPUT") {
            let mut removed: Vec<_> = result.removed_edge_ids.into_iter().collect();
            removed.sort();
            let rows = (
                result.edges,
                result.proofs,
                result.diagnostics,
                removed,
                result.fallbacks,
            );
            std::fs::write(
                std::path::Path::new(&dir).join(case),
                serde_json::to_vec(&rows).unwrap(),
            )
            .unwrap();
        }
    }
}
