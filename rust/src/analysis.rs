use crate::catalog::{Capture, CaptureData};
use crate::snapshot::borrowed::StringNode;
use crate::wire::value::JsonValue;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

mod evidence;
#[cfg(test)]
mod oracle;
pub(crate) mod parser;
mod predicates;
mod projection;
mod query;
mod routines;

pub(crate) use projection::analyze as project_views;

// A scan keeps one of these on the stack. Boxing the projected result would
// add an allocation on the compact capture path.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ViewAnalysis {
    Pending,
    Projected(projection::Records, Option<SimpleRoutines>),
    NeedsResolver,
}

pub(crate) struct SimpleRoutines(Changes);

impl ViewAnalysis {
    pub(crate) fn needs_inventory(&self) -> bool {
        matches!(self, Self::Projected(_, None) | Self::NeedsResolver)
    }
}

#[derive(Default)]
struct Changes {
    edges: Vec<Value>,
    proofs: Vec<Value>,
    diagnostics: Vec<Value>,
    removed: HashSet<String>,
    fallbacks: usize,
}

pub(crate) fn prepare(capture: &CaptureData<impl StringNode>) -> ViewAnalysis {
    let Some(records) = projection::analyze(capture) else {
        return ViewAnalysis::NeedsResolver;
    };
    ViewAnalysis::Projected(
        records,
        routines::analyze_simple(capture).map(SimpleRoutines),
    )
}

fn native(capture: &Capture, mut views: ViewAnalysis) -> Option<Changes> {
    let mut parser = parser::Parser::for_version(capture.version);
    let catalog = query::Catalog::new(capture);
    let mut definitions = Changes::default();
    predicates::analyze(&catalog, &mut parser, &mut definitions)?;
    let prepared = match &mut views {
        ViewAnalysis::Projected(_, routines) => routines.take(),
        _ => None,
    };
    let mut changes = match prepared {
        Some(SimpleRoutines(changes)) => changes,
        None => routines::analyze(&catalog, &mut parser)?,
    };
    definitions.edges.append(&mut changes.edges);
    changes.edges = definitions.edges;
    let projected = match views {
        ViewAnalysis::Pending => projection::analyze(capture),
        ViewAnalysis::Projected(records, _) => Some(records),
        ViewAnalysis::NeedsResolver => None,
    };
    if let Some((view_edges, view_proofs)) = projected {
        changes.edges.extend(view_edges.into_values());
        let offset = changes.proofs.len();
        changes
            .proofs
            .extend(view_proofs.into_values().enumerate().map(|(i, mut proof)| {
                if offset != 0 {
                    proof["id"] = Value::String(format!("e{}", offset + i));
                }
                proof
            }));
    } else {
        query::views(&catalog, &mut parser, &mut changes)?;
    }
    Some(changes)
}

pub fn analyze(mut capture: Capture, views: ViewAnalysis) -> Result<Value, String> {
    let changes =
        native(&capture, views).ok_or("this capture requires unsupported SQL analysis")?;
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
        deferred: Default::default(),
        version: 160000,
    };
    assert_eq!(
        analyze(capture, ViewAnalysis::NeedsResolver).unwrap_err(),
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

pub(crate) fn missing_evidence(snapshot: &impl JsonValue) -> Vec<Value> {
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
