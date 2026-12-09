use crate::catalog::{Capture, CaptureData};
use crate::wire::value::JsonValue;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod oracle;
pub(crate) mod parser;
mod predicates;
mod projection;
mod query;
mod routines;

pub(crate) use projection::analyze as project_views;

pub(crate) enum ViewAnalysis {
    Pending,
    Projected(Vec<Value>, Vec<Value>, Option<SimpleRoutines>),
    NeedsResolver,
}

pub(crate) struct SimpleRoutines(Changes);

impl ViewAnalysis {
    pub(crate) fn needs_inventory(&self) -> bool {
        matches!(self, Self::Projected(_, _, None) | Self::NeedsResolver)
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

pub(crate) fn prepare(capture: &CaptureData<impl JsonValue>) -> ViewAnalysis {
    let Some((edges, proofs)) = projection::analyze(capture) else {
        return ViewAnalysis::NeedsResolver;
    };
    ViewAnalysis::Projected(
        edges,
        proofs,
        routines::analyze_simple(capture).map(SimpleRoutines),
    )
}

fn native(capture: &Capture, mut views: ViewAnalysis) -> Option<Changes> {
    let mut parser = parser::Parser::for_version(capture.version);
    let mut definitions = Changes::default();
    predicates::analyze(capture, &mut parser, &mut definitions)?;
    let prepared = match &mut views {
        ViewAnalysis::Projected(_, _, routines) => routines.take(),
        _ => None,
    };
    let mut changes = match prepared {
        Some(SimpleRoutines(changes)) => changes,
        None => routines::analyze(capture, &mut parser)?,
    };
    definitions.edges.append(&mut changes.edges);
    changes.edges = definitions.edges;
    let projected = match views {
        ViewAnalysis::Pending => projection::analyze(capture),
        ViewAnalysis::Projected(edges, proofs, _) => Some((edges, proofs)),
        ViewAnalysis::NeedsResolver => None,
    };
    if let Some((view_edges, mut view_proofs)) = projected {
        changes.edges.extend(view_edges);
        if !changes.proofs.is_empty() {
            for (i, proof) in view_proofs.iter_mut().enumerate() {
                proof["id"] = Value::String(format!("e{}", changes.proofs.len() + i));
            }
        }
        changes.proofs.extend(view_proofs);
    } else {
        query::views(capture, &mut parser, &mut changes)?;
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
    let reserved: HashSet<_> = ["objects", "columns", "relationships", "evidence"]
        .into_iter()
        .flat_map(rows)
        .filter_map(|v| v["id"].as_str())
        .filter(|id| id.starts_with('e'))
        .collect();
    let mut next = snapshot["evidence"].as_array().unwrap().len();
    let mut proofs = Vec::new();
    for r in rows("relationships") {
        let source = r["source"].as_str().unwrap();
        if !seen.contains(r["id"].as_str().unwrap()) && defs.contains(source) {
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
