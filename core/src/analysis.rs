use crate::catalog::Capture;
use crate::wire::value::field;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ops::Range;

mod evidence;
mod oid;
pub(crate) mod parser;
mod query;
mod routines;

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[derive(Default)]
struct AnalysisResult {
    edges: Vec<Value>,
    added_edge_ids: HashSet<String>,
    proofs: Vec<Value>,
    diagnostics: Vec<Value>,
    removed_edge_ids: HashSet<String>,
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
        if !catalog.has_edge(&id) && self.added_edge_ids.insert(id.clone()) {
            self.edges.push(
                json!({"id":id,"kind":kind,"source":source,"target":target,"provenance":origin}),
            );
        }
        id
    }

    fn push_proof(
        &mut self,
        owner_id: &str,
        relationship_id: String,
        snippet: String,
        range: Option<Range<usize>>,
    ) {
        let mut proof = json!({"ownerId":owner_id,"provenance":"parsed"});
        proof["id"] = format!("e{}", self.proofs.len()).into();
        proof["relationshipId"] = relationship_id.into();
        proof["snippet"] = snippet.into();
        if let Some(range) = range {
            proof["start"] = range.start.into();
            proof["end"] = range.end.into();
        }
        self.proofs.push(proof);
    }

    fn append(&mut self, other: Self) {
        self.edges.extend(
            other
                .edges
                .into_iter()
                .filter(|e| self.added_edge_ids.insert(field(e, "id").into())),
        );
        for mut proof in other.proofs {
            proof["id"] = format!("e{}", self.proofs.len()).into();
            self.proofs.push(proof);
        }
        self.diagnostics.extend(other.diagnostics);
        self.removed_edge_ids.extend(other.removed_edge_ids);
        self.fallbacks += other.fallbacks;
    }

    fn apply_to(self, snapshot: &mut Value) {
        let relationships = snapshot["relationships"].as_array_mut().unwrap();
        if !self.removed_edge_ids.is_empty() {
            relationships.retain(|edge| !self.removed_edge_ids.contains(field(edge, "id")));
        }
        relationships.extend(self.edges);
        snapshot["evidence"] = self.proofs.into();

        let warnings = snapshot["diagnostics"]["warnings"].as_array_mut().unwrap();
        if self.fallbacks > 0 {
            warnings.push(format!("{} routines required fallback analysis", self.fallbacks).into());
        }
        if !self.diagnostics.is_empty() {
            warnings.push(format!("{} unresolved SQL references", self.diagnostics.len()).into());
        }
        snapshot["diagnostics"]["unresolved"] = self.diagnostics.into();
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

pub fn analyze(capture: &mut Capture, worker_path: &std::path::Path) -> Result<(), String> {
    let mut parser = parser::Parser::new(capture.version, worker_path);
    let result = analyze_definitions(&query::Catalog::new(capture), &mut parser);
    if let Some(error) = parser.failure {
        return Err(error.into());
    }
    result
        .ok_or("this capture requires unsupported SQL analysis")?
        .apply_to(&mut capture.snapshot);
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
    let owners: HashSet<_> = rows("definitions")
        .filter(|d| d["sql"].as_str() != Some(""))
        .map(|d| d["ownerId"].as_str().unwrap())
        .collect();
    if owners.is_empty() {
        return Vec::new();
    }
    let covered: HashSet<_> = rows("evidence")
        .map(|e| e["relationshipId"].as_str().unwrap())
        .collect();
    let mut reserved_ids = None;
    let mut next = rows("evidence").len();
    let mut proofs = Vec::new();
    for edge in rows("relationships") {
        let source = edge["source"].as_str().unwrap();
        if !owners.contains(source) || covered.contains(edge["id"].as_str().unwrap()) {
            continue;
        }
        let reserved = reserved_ids.get_or_insert_with(|| {
            ["objects", "columns", "relationships", "evidence"]
                .into_iter()
                .flat_map(rows)
                .filter_map(|row| row["id"].as_str())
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
        let mut proof = json!({
            "ownerId": source, "relationshipId": edge["id"].as_str(),
            "provenance": edge["provenance"].as_str(), "snippet": ""
        });
        proof["id"] = id.into();
        proofs.push(proof);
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
