//! cargo test --release --locked -p postgres-viz-core declaration_workloads -- --ignored --nocapture
//! DECLARATION_COUNT controls declarations per block. DECLARATION_BLOCKS repeats the block.
//! PL_TABLES adds catalog tables and PL_ROUTINES sets the number of procedures.
//! DECLARATION_OUTPUT saves complete analysis results.
use super::*;
use std::{fmt::Write, hint::black_box, time::Instant};

#[test]
#[ignore = "release PL/pgSQL benchmark"]
fn declaration_workloads() {
    let count = std::env::var("DECLARATION_COUNT").map_or(1200, |s| s.parse().unwrap());
    let blocks = std::env::var("DECLARATION_BLOCKS").map_or(1, |s| s.parse().unwrap());
    let tables = std::env::var("PL_TABLES").map_or(0, |s| s.parse::<usize>().unwrap());
    let routines = std::env::var("PL_ROUTINES").map_or(1, |s| s.parse::<usize>().unwrap());
    for (case, statement) in [
        ("read", "PERFORM actor FROM s.events"),
        ("filter", "PERFORM actor FROM s.events WHERE actor = v1"),
        ("insert", "INSERT INTO s.events(actor) VALUES (v1)"),
        ("update", "UPDATE s.events SET actor = v1 WHERE actor = $1"),
        ("delete", "DELETE FROM s.events WHERE actor = v1"),
        ("aggregate", "PERFORM count(actor) FROM s.events"),
        (
            "copy",
            "INSERT INTO s.events(actor) SELECT actor FROM s.events",
        ),
        (
            "conditional",
            "IF v1 IS NULL THEN PERFORM actor FROM s.events; END IF",
        ),
        (
            "loop",
            "WHILE false LOOP PERFORM actor FROM s.events; END LOOP",
        ),
        (
            "nested",
            "DECLARE v1 bigint; BEGIN PERFORM actor FROM s.events WHERE actor = v1; END",
        ),
        (
            "exception",
            "BEGIN PERFORM actor FROM s.events; EXCEPTION WHEN OTHERS THEN RAISE; END",
        ),
        ("dynamic", "EXECUTE 'SELECT actor FROM s.events'"),
        ("compact", "PERFORM actor FROM s.events"),
        ("quoted", "PERFORM actor FROM s.events"),
    ] {
        let mut body = String::from("DECLARE\n");
        for i in 1..=count {
            match case {
                "compact" => write!(body, "v{i} int; "),
                "quoted" => writeln!(body, "\"売上 {i}\" bigint;"),
                _ => writeln!(body, "  v{i} bigint;"),
            }
            .unwrap();
        }
        write!(body, "\nBEGIN\n {statement};\nEND;").unwrap();
        if blocks > 1 {
            body = format!("BEGIN\n{}END;", (body + "\n").repeat(blocks));
        }
        let mut cap = tests::fixture("plpgsql", &body);
        for i in 1..routines {
            let mut routine = cap.metadata[0].1.clone();
            routine["id"] = format!("proc{i}").into();
            routine["definition"] = routine["definition"]
                .as_str()
                .unwrap()
                .replacen("log_event", &format!("log_event_{i}"), 1)
                .into();
            cap.metadata.push(("routine".into(), routine));
        }
        for i in 0..tables {
            let id = format!("table{i}");
            let name = format!("ledger_{i}");
            cap.snapshot["objects"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"schema":"s","name":name,"kind":"table"}));
            cap.metadata.push((
                "rowtype_relation".into(),
                json!({"name":name,"schema":"s","relation":id}),
            ));
            cap.metadata
                .push(("visible_relation".into(), json!({"name":name,"id":id})));
        }
        let start = Instant::now();
        let result = analyze(
            &query::Catalog::new(black_box(&cap)),
            &mut Parser::for_test(),
        )
        .unwrap_or_else(|| panic!("{case}"));
        let elapsed = start.elapsed();
        assert_eq!(result.fallbacks, 0, "{case}");
        assert!(!result.edges.is_empty(), "{case}");
        assert!(result.proofs.len() >= routines, "{case}");
        println!("bench {case} {}", elapsed.as_nanos());
        if let Some(dir) = std::env::var_os("DECLARATION_OUTPUT") {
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
