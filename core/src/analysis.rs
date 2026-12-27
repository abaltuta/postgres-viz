use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::HashSet;

mod evidence;
mod oid;
pub(crate) mod parser;
mod query;
mod routines;

fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[derive(Default)]
struct Changes {
    edges: Vec<Value>,
    proofs: Vec<Value>,
    diagnostics: Vec<Value>,
    removed: HashSet<String>,
    fallbacks: usize,
}

fn batch(
    items: &[&Value],
    parser: &mut parser::Parser,
    changes: &mut Changes,
    run: impl Fn(&[&Value], &mut parser::Parser, &mut Changes) -> Option<()> + Sync,
) -> Option<()> {
    // Starting another isolated parser costs more than it saves on small batches.
    if items.len() < 64 {
        return run(items, parser, changes);
    }
    let (first, last) = items.split_at(items.len() / 2);
    let mut second = parser.fork();
    let mut tail = Changes::default();
    let (tail_result, first_result) = crate::join(
        || run(last, &mut second, &mut tail),
        || run(first, parser, changes),
    );
    parser.failure = parser.failure.or(second.failure);
    first_result?;
    tail_result?;

    // Keep catalog order, including evidence IDs, regardless of completion order.
    let seen: HashSet<_> = changes.edges.iter().map(|e| field(e, "id")).collect();
    tail.edges.retain(|e| !seen.contains(field(e, "id")));
    changes.edges.extend(tail.edges);
    for mut proof in tail.proofs {
        proof["id"] = format!("e{}", changes.proofs.len()).into();
        changes.proofs.push(proof);
    }
    changes.diagnostics.extend(tail.diagnostics);
    changes.removed.extend(tail.removed);
    changes.fallbacks += tail.fallbacks;
    Some(())
}

fn native(capture: &Capture, parser: &mut parser::Parser) -> Option<Changes> {
    let catalog = query::Catalog::new(capture);
    let mut definitions = catalog.predicate_edges();
    let mut changes = routines::analyze(&catalog, parser)?;
    definitions.append(&mut changes.edges);
    changes.edges = definitions;
    query::views(&catalog, parser, &mut changes)?;
    Some(changes)
}

pub fn analyze(mut capture: Capture, worker: &std::path::Path) -> Result<Value, String> {
    let mut parser = parser::Parser::with_worker(capture.version, worker);
    let changes = native(&capture, &mut parser);
    if let Some(error) = parser.failure {
        return Err(error.into());
    }
    drop(parser);
    let changes = changes.ok_or("this capture requires unsupported SQL analysis")?;
    apply_changes(&mut capture.snapshot, changes);
    capture.strip_column_types();
    complete_evidence(&mut capture.snapshot);
    Ok(capture.snapshot)
}

#[test]
fn unsupported_analysis_reports_native_error() {
    let capture = Capture {
        snapshot: json!({
            "objects": [{"id":"r1","kind":"view"}],
            "columns": [],
            "relationships": [],
            "definitions": [{"ownerId":"r1","sql":"SELECT ("}]
        }),
        metadata: Vec::new(),
        version: 160000,
    };
    assert_eq!(
        analyze(capture, std::path::Path::new("")).unwrap_err(),
        "this capture requires unsupported SQL analysis"
    );
}

fn apply_changes(snapshot: &mut Value, changes: Changes) {
    let relationships = snapshot["relationships"].as_array_mut().unwrap();
    relationships.retain(|e| {
        !changes
            .removed
            .contains(e["id"].as_str().unwrap_or_default())
    });
    relationships.extend(changes.edges);
    snapshot["evidence"] = changes.proofs.into();
    let warnings = snapshot["diagnostics"]["warnings"].as_array_mut().unwrap();
    if changes.fallbacks > 0 {
        warnings.push(format!("{} routines required fallback analysis", changes.fallbacks).into());
    }
    if !changes.diagnostics.is_empty() {
        warnings.push(format!("{} unresolved SQL references", changes.diagnostics.len()).into());
    }
    snapshot["diagnostics"]["unresolved"] = changes.diagnostics.into();
}

fn complete_evidence(snapshot: &mut Value) {
    let proofs = missing_evidence(snapshot);
    snapshot["evidence"].as_array_mut().unwrap().extend(proofs);
}

fn missing_evidence(snapshot: &Value) -> Vec<Value> {
    let rows = |k: &str| snapshot[k].as_array().unwrap().iter();
    let defs: HashSet<_> = rows("definitions")
        .filter(|d| d["sql"].as_str() != Some(""))
        .map(|d| d["ownerId"].as_str().unwrap())
        .collect();
    if defs.is_empty() {
        return Vec::new();
    }
    let seen: HashSet<_> = rows("evidence")
        .map(|e| e["relationshipId"].as_str().unwrap())
        .collect();
    let mut reserved = None;
    let mut next = snapshot["evidence"].as_array().unwrap().len();
    let mut proofs = Vec::new();
    for r in rows("relationships") {
        let source = r["source"].as_str().unwrap();
        if defs.contains(source) && !seen.contains(r["id"].as_str().unwrap()) {
            let reserved = reserved.get_or_insert_with(|| {
                ["objects", "columns", "relationships", "evidence"]
                    .into_iter()
                    .flat_map(rows)
                    .filter_map(|v| v["id"].as_str())
                    .filter(|id| id.starts_with('e'))
                    .collect::<HashSet<_>>()
            });
            let id = loop {
                let id = format!("e{next}");
                next += 1;
                if !reserved.contains(id.as_str()) {
                    break id;
                }
            };
            proofs.push(json!({"id":id, "relationshipId":r["id"].as_str(), "ownerId":source,"provenance":r["provenance"].as_str(), "snippet":""}));
        }
    }
    proofs
}

#[test]
fn missing_evidence_skips_ids_already_used_in_the_snapshot() {
    let snapshot = json!({
        "objects": [{"id":"e1"}],
        "columns": [{"id":"e2"}],
        "relationships": [
            {"id":"e3","source":"r1","provenance":"catalog"},
            {"id":"covered","source":"r1","provenance":"catalog"},
            {"id":"missing","source":"r1","provenance":"catalog"}
        ],
        "definitions": [{"ownerId":"r1","sql":"SELECT 1"}],
        "evidence": [{"id":"e4","relationshipId":"covered"}]
    });
    assert_eq!(
        missing_evidence(&snapshot),
        [
            json!({"id":"e5","relationshipId":"e3","ownerId":"r1","provenance":"catalog","snippet":""}),
            json!({"id":"e6","relationshipId":"missing","ownerId":"r1","provenance":"catalog","snippet":""}),
        ]
    );
}
