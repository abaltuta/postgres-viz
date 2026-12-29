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
struct AnalysisResult {
    edges: Vec<Value>,
    added: HashSet<String>,
    proofs: Vec<Value>,
    diagnostics: Vec<Value>,
    removed: HashSet<String>,
    fallbacks: usize,
}

impl AnalysisResult {
    // Every occurrence can have evidence, even when the relationship already exists.
    fn edge(
        &mut self,
        catalog: &query::Catalog,
        source: &str,
        kind: &str,
        target: &str,
        origin: &str,
    ) -> String {
        let id = format!("{kind}|{source}|{target}");
        if !catalog.has_edge(&id) && self.added.insert(id.clone()) {
            self.edges.push(
                json!({"id":id,"kind":kind,"source":source,"target":target,"provenance":origin}),
            );
        }
        id
    }

    fn append(&mut self, other: Self) {
        self.edges.extend(
            other
                .edges
                .into_iter()
                .filter(|e| self.added.insert(field(e, "id").into())),
        );
        for mut proof in other.proofs {
            proof["id"] = format!("e{}", self.proofs.len()).into();
            self.proofs.push(proof);
        }
        self.diagnostics.extend(other.diagnostics);
        self.removed.extend(other.removed);
        self.fallbacks += other.fallbacks;
    }
}

fn batch(
    items: &[&Value],
    parser: &mut parser::Parser,
    result: &mut AnalysisResult,
    run: impl Fn(&[&Value], &mut parser::Parser, &mut AnalysisResult) -> Option<()> + Sync,
) -> Option<()> {
    if items.is_empty() {
        return Some(());
    }
    // Starting another isolated parser costs more than it saves on small batches.
    if items.len() < 64 {
        return run(items, parser, result);
    }
    let (first, last) = items.split_at(items.len() / 2);
    let mut second = parser.fork();
    let mut tail = AnalysisResult::default();
    let (tail_result, first_result) = crate::join(
        || run(last, &mut second, &mut tail),
        || run(first, parser, result),
    );
    parser.failure = parser.failure.or(second.failure);
    first_result?;
    tail_result?;

    // Keep catalog order, including evidence IDs, regardless of completion order.
    result.append(tail);
    Some(())
}

fn analyze_definitions(
    catalog: &query::Catalog,
    parser: &mut parser::Parser,
) -> Option<AnalysisResult> {
    let mut result = AnalysisResult::default();
    catalog.predicate_edges(&mut result);
    routines::analyze_into(catalog, parser, &mut result)?;
    query::views(catalog, parser, &mut result)?;
    Some(result)
}

pub fn analyze(catalog_capture: &mut Capture, worker_path: &std::path::Path) -> Result<(), String> {
    let mut parser = parser::Parser::new(catalog_capture.version, worker_path);
    let catalog = query::Catalog::new(catalog_capture);
    let result = analyze_definitions(&catalog, &mut parser);
    if let Some(error) = parser.failure {
        return Err(error.into());
    }
    let result = result.ok_or("this capture requires unsupported SQL analysis")?;

    let snapshot = &mut catalog_capture.snapshot;
    let relationships = snapshot["relationships"].as_array_mut().unwrap();
    relationships.retain(|e| {
        !result
            .removed
            .contains(e["id"].as_str().unwrap_or_default())
    });
    relationships.extend(result.edges);
    snapshot["evidence"] = result.proofs.into();
    let warnings = snapshot["diagnostics"]["warnings"].as_array_mut().unwrap();
    if result.fallbacks > 0 {
        warnings.push(format!("{} routines required fallback analysis", result.fallbacks).into());
    }
    if !result.diagnostics.is_empty() {
        warnings.push(format!("{} unresolved SQL references", result.diagnostics.len()).into());
    }
    snapshot["diagnostics"]["unresolved"] = result.diagnostics.into();
    Ok(())
}

#[test]
fn empty_batch_does_not_initialize_analysis() {
    batch(
        &[],
        &mut parser::Parser::for_test(),
        &mut AnalysisResult::default(),
        |_, _, _| panic!("empty batch started analysis"),
    )
    .unwrap();
}

#[test]
fn unsupported_sql_returns_an_analysis_error() {
    let mut capture = Capture {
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
        analyze(&mut capture, std::path::Path::new("")).unwrap_err(),
        "this capture requires unsupported SQL analysis"
    );
}

pub(crate) fn complete_evidence(snapshot: &mut Value) {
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
