use super::*;
use std::path::Path;

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
#[ignore = "set PGVIZ_CORPUS to live integration captures (each directory has input.json and go.json)"]
fn replay_live_integration_corpus() {
    let dir = std::env::var("PGVIZ_CORPUS").unwrap();
    let mut cases: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|d| d.unwrap().path())
        .filter(|p| p.join("input.json").is_file())
        .collect();
    cases.sort();
    assert!(!cases.is_empty());
    let mut failures = Vec::new();
    for path in cases {
        let v = read(&path.join("input.json"));
        let mut c = Capture {
            deferred: Default::default(),
            snapshot: v[0].clone(),
            version: v[1].as_i64().unwrap() as i32,
            metadata: serde_json::from_value(v[2].clone()).unwrap(),
        };
        let want = read(&path.join("go.json"));
        let label = path.file_name().unwrap().to_string_lossy();
        let mut parser = parser::Parser::for_version(c.version);
        let catalog = query::Catalog::new(&c);
        let mut issues = Vec::new();
        for (_, r) in c
            .metadata
            .iter()
            .filter(|(k, r)| k == "routine" && r["language"] == "sql")
        {
            let mut changes = Changes::default();
            let status = if r["hasSQLBody"] == true {
                query::standard(
                    &catalog,
                    &mut parser,
                    r,
                    &mut changes,
                    &mut query::AddedEdges::default(),
                )
            } else {
                query::routine(
                    &catalog,
                    &mut parser,
                    r,
                    &mut changes,
                    &mut query::AddedEdges::default(),
                )
            };
            let normalize = |v: &Value| {
                let mut v = v.clone();
                v.as_object_mut().unwrap().remove("id");
                v
            };
            let proofs = want["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["ownerId"] == r["id"] && e["snippet"] != "");
            let diags = want["diagnostics"]["unresolved"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["ownerId"] == r["id"]);
            let reason = if status.is_none() {
                Some("unsupported")
            } else if proofs
                .clone()
                .map(normalize)
                .ne(changes.proofs.iter().map(normalize))
            {
                Some("evidence")
            } else if diags.clone().ne(&changes.diagnostics) {
                Some("diagnostics")
            } else {
                None
            };
            if reason.is_some()
                && std::env::var("PGVIZ_ORACLE_DETAIL")
                    .ok()
                    .is_some_and(|ids| ids.split(',').any(|name| r["name"] == name))
            {
                println!(
                    "{label} {} want={:?} actual={:?} want_diagnostics={:?} actual_diagnostics={:?}",
                    r["name"],
                    proofs.map(normalize).collect::<Vec<_>>(),
                    changes.proofs.iter().map(normalize).collect::<Vec<_>>(),
                    diags.collect::<Vec<_>>(),
                    changes.diagnostics
                );
            }
            if let Some(reason) = reason {
                issues.push(format!("{} {reason}", r["name"]));
            }
        }
        issues.sort();
        let mut view_issues = Vec::new();
        for def in c.snapshot["definitions"].as_array().unwrap() {
            let id = &def["ownerId"];
            let Some(obj) =
                c.snapshot["objects"].as_array().unwrap().iter().find(|o| {
                    o["id"] == *id && matches!(o["kind"].as_str(), Some("view" | "matview"))
                })
            else {
                continue;
            };
            let mut changes = Changes::default();
            let status = query::view(&catalog, &mut parser, &mut changes, def);
            let normalized = |v: &Value| {
                let mut v = v.clone();
                v.as_object_mut().unwrap().remove("id");
                v
            };
            let expected = want["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| e["ownerId"] == *id && e["snippet"] != "");
            let outputs: HashSet<_> = c.snapshot["columns"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|v| v["objectId"] == *id)
                .filter_map(|v| v["id"].as_str())
                .collect();
            let edges = want["relationships"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|e| {
                    outputs.contains(e["source"].as_str().unwrap_or("")) && e["kind"] == "selects"
                });
            let actual = changes.edges.iter().filter(|e| {
                outputs.contains(e["source"].as_str().unwrap_or("")) && e["kind"] == "selects"
            });
            let reason = if status.is_none() {
                Some("unsupported")
            } else if expected
                .map(normalized)
                .ne(changes.proofs.iter().map(normalized))
            {
                Some("evidence")
            } else if edges.ne(actual) {
                Some("lineage")
            } else {
                None
            };
            if let Some(reason) = reason {
                view_issues.push(format!("{} {reason}", obj["name"]));
            }
        }
        if !view_issues.is_empty() {
            println!("{label} view issues {view_issues:?}");
        }
        let summary =
            if let Some(changes) = native(&c, ViewAnalysis::Pending, std::path::Path::new("")) {
                apply_changes(&mut c.snapshot, changes);
                complete_evidence(&mut c.snapshot);
                c.snapshot["capturedAt"] = want["capturedAt"].clone();
                let mismatches: Vec<_> = want
                    .as_object()
                    .unwrap()
                    .keys()
                    .filter(|k| c.snapshot[*k] != want[*k])
                    .collect();
                if std::env::var("PGVIZ_ORACLE_DIFF").is_ok() {
                    for key in ["relationships", "evidence"] {
                        let expected = want[key].as_array().unwrap();
                        let actual = c.snapshot[key].as_array().unwrap();
                        if expected != actual {
                            let missing: Vec<_> = expected
                                .iter()
                                .filter(|e| !actual.contains(e))
                                .take(8)
                                .collect();
                            let extra: Vec<_> = actual
                                .iter()
                                .filter(|e| !expected.contains(e))
                                .take(8)
                                .collect();
                            println!(
                                "{label} {key} lengths {} vs {} missing {} extra {}",
                                expected.len(),
                                actual.len(),
                                json!(missing),
                                json!(extra)
                            );
                        }
                    }
                }
                if mismatches.is_empty() {
                    "exact".to_owned()
                } else {
                    format!("mismatch {mismatches:?}")
                }
            } else {
                "unsupported".into()
            };
        println!("{label}: {summary}; SQL owners {issues:?}");
        if summary != "exact" {
            failures.push(label.into_owned());
        }
    }
    assert!(
        failures.is_empty(),
        "{} incomplete captures",
        failures.len()
    );
}
