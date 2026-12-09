use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::process::{ChildStdin, Command, Stdio};

#[cfg(test)]
mod oracle;
pub(crate) mod parser;
mod predicates;
mod projection;
mod query;
mod routines;

#[derive(Default)]
struct Changes {
    edges: Vec<Value>,
    proofs: Vec<Value>,
    diagnostics: Vec<Value>,
    removed: HashSet<String>,
    fallbacks: usize,
}

fn native(capture: &Capture) -> Option<Changes> {
    let mut parser = parser::Parser::for_version(capture.version);
    let mut definitions = Changes::default();
    predicates::analyze(capture, &mut parser, &mut definitions)?;
    let mut changes = routines::analyze(capture, &mut parser)?;
    definitions.edges.append(&mut changes.edges);
    changes.edges = definitions.edges;
    if let Some((view_edges, mut view_proofs)) = projection::analyze(capture) {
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

pub fn analyze(mut capture: Capture) -> Result<Value, String> {
    if let Some(changes) = native(&capture) {
        apply_changes(&mut capture.snapshot, changes);
        capture.strip_column_types(false);
    } else {
        compatible(&mut capture)?;
    }
    complete_evidence(&mut capture.snapshot);
    Ok(capture.snapshot)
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

fn compatible(capture: &mut Capture) -> Result<(), String> {
    capture.prepare_helper_metadata();
    let output = helper(
        &[],
        "this capture requires SQL analysis outside the native Rust subset",
        |input| {
            serde_json::to_writer(
                input,
                &(&capture.snapshot, capture.version, &capture.metadata),
            )
        },
    )?;
    let (relationships, evidence, diagnostics): (Value, Value, Value) =
        serde_json::from_slice(&output).map_err(|e| e.to_string())?;
    capture.snapshot["relationships"] = relationships;
    capture.snapshot["evidence"] = evidence;
    capture.snapshot["diagnostics"] = diagnostics;
    Ok(())
}

pub(crate) fn compatible_capture(
    option: &str,
    conn: &str,
    include: &[String],
    exclude: &[String],
    include_fk: bool,
) -> Result<Value, String> {
    let output = helper(
        &["__capture"],
        &format!(
            "connection option {option} requires the Go compatibility helper; unset PGVIZ_ANALYZER=native to enable it"
        ),
        |input| serde_json::to_writer(input, &(conn, include, exclude, include_fk)),
    )?;
    let (snapshot, error): (Option<Value>, Option<String>) =
        serde_json::from_slice(&output).map_err(|e| e.to_string())?;
    match (snapshot, error) {
        (Some(snapshot), None) => Ok(snapshot),
        (None, Some(error)) => Err(error),
        _ => Err("invalid response from postgres-viz-analyzer".into()),
    }
}

fn helper(
    args: &[&str],
    native_only_error: &str,
    write_input: impl FnOnce(&mut BufWriter<ChildStdin>) -> serde_json::Result<()>,
) -> Result<Vec<u8>, String> {
    let configured = std::env::var_os("PGVIZ_ANALYZER");
    if configured.as_deref() == Some(std::ffi::OsStr::new("native")) {
        return Err(native_only_error.into());
    }
    let path = match configured {
        Some(path) => path.into(),
        None => std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name(format!(
                "postgres-viz-analyzer{}",
                std::env::consts::EXE_SUFFIX
            )),
    };
    let mut child = Command::new(path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start postgres-viz-analyzer: {e}"))?;
    // The helper consumes its entire input before producing any output.
    let write = (|| {
        let mut input = BufWriter::new(child.stdin.take().unwrap());
        write_input(&mut input)?;
        input.flush().map_err(serde_json::Error::io)
    })();
    if let Err(e) = write {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e.to_string());
    }
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("SQL analysis helper failed".into());
    }
    Ok(output.stdout)
}

fn complete_evidence(snapshot: &mut Value) {
    let rows = |k: &str| snapshot[k].as_array().unwrap().iter();
    let defs: HashSet<_> = rows("definitions")
        .filter(|d| d["sql"] != "")
        .map(|d| d["ownerId"].as_str().unwrap())
        .collect();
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
            proofs.push(json!({"id":id, "relationshipId":r["id"], "ownerId":source,"provenance":r["provenance"], "snippet":""}));
        }
    }
    snapshot["evidence"].as_array_mut().unwrap().extend(proofs);
}
