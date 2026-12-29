use super::{
    Node, field,
    query::{Labels, decode_selector, edge_fields, text},
    rows,
};
use crate::wire::{json_string, value::JsonValue};
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque, hash_map::Entry};
use std::fmt::Write;

#[derive(Default, Copy, Clone)]
pub struct ImpactOptions<'a> {
    pub target: Option<(&'a str, bool)>,
    pub object_scope: bool,
}

#[derive(Serialize)]
struct Endpoint<'a> {
    id: &'a str,
    kind: &'a str,
    name: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Expansion<'a> {
    columns: Vec<Endpoint<'a>>,
    distance: usize,
    object_id: &'a str,
    object_name: String,
}

pub(super) fn impact(
    snapshot: &Node<'_>,
    worker_path: &std::path::Path,
    (selector, column): (&str, bool),
    direction: &str,
    depth: Option<usize>,
    json_output: bool,
    options: ImpactOptions<'_>,
) -> Result<String, String> {
    let selector = decode_selector(selector)?;
    if selector.is_empty() {
        return Err("impact requires exactly one of --column or --object".into());
    }
    let (from, to) = edge_fields(direction)?;
    if depth == Some(0) {
        return Err("--depth must be a positive integer".into());
    }
    if options.object_scope {
        if options.target.is_some() {
            return Err("--object-scope cannot be combined with --to-column or --to-object".into());
        }
        if column || direction != "incoming" {
            return Err("--object-scope requires an incoming --object impact check".into());
        }
    }

    let labels = Labels::new(snapshot);
    let selected = labels.resolve(&selector, column, worker_path)?;
    let id = field(selected, "id");
    let destination = if let Some((selector, column)) = options.target {
        let selector = decode_selector(selector)?;
        if selector.is_empty() {
            return Err("impact requires a non-empty destination".into());
        }
        let row = labels.resolve(&selector, column, worker_path)?;
        Some(field(row, "id"))
    } else {
        None
    };
    let columns = rows(snapshot, "columns");
    let named_endpoint = |id| Endpoint {
        id,
        kind: labels.kind(id),
        name: labels.endpoint(id),
    };
    let subject = if column { "column" } else { "object" };
    let mut scope = vec![id];
    if !column {
        scope.extend(
            columns
                .iter()
                .filter(|c| field(*c, "objectId") == id)
                .map(|c| field(c, "id")),
        );
        scope.extend(
            rows(snapshot, "objects")
                .iter()
                .filter(|o| field(*o, "parentId") == id)
                .map(|o| field(o, "id")),
        );
    }

    let adjacency = super::group_rows(rows(snapshot, "relationships"), from);
    let mut queue: VecDeque<_> = scope.iter().map(|&id| (id, 0)).collect();
    let roots: HashSet<_> = scope.iter().copied().collect();

    let warning_count = rows(&snapshot["diagnostics"], "warnings").len();
    let unresolved: Vec<_> = rows(&snapshot["diagnostics"], "unresolved")
        .iter()
        .map(|diagnostic| {
            let owner = field(diagnostic, "ownerId");
            let mut entry = json!({
                "ownerId": owner,
                "ownerName": labels.endpoint(owner),
                "identifier": field(diagnostic, "identifier"),
                "reason": field(diagnostic, "reason"),
            });
            let candidates = rows(diagnostic, "candidateIds");
            if !candidates.is_empty() {
                entry["candidates"] = Value::Array(
                    candidates
                        .iter()
                        .map(|candidate| {
                            let id = candidate.as_str().unwrap();
                            json!({"id": id, "name": labels.endpoint(id), "inScope": roots.contains(id)})
                        })
                        .collect(),
                );
            }
            entry
        })
        .collect();
    let mut diagnostics = json!({
        "warningCount": warning_count,
        "unresolvedCount": unresolved.len(),
    });
    diagnostics["unresolved"] = Value::Array(unresolved);
    if !super::diagnostics_known(snapshot) {
        diagnostics["notice"] = json!(super::UNKNOWN_DIAGNOSTICS);
    }

    let mut scope_expansions = Vec::new();
    let (links, truncated, found) = if let Some(id) = destination {
        let (path, truncated) = shortest_path(queue, &adjacency, from, to, id, depth);
        let found = path.is_some();
        let links = path
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, edge)| (edge, index + 1))
            .collect();
        (links, truncated, found)
    } else {
        let members = options
            .object_scope
            .then(|| super::group_rows(columns, "objectId"));
        let mut visited = roots;
        let mut links = Vec::new();
        let mut truncated = false;
        while let Some((id, distance)) = queue.pop_front() {
            let Some(edges) = adjacency.get(id) else {
                continue;
            };
            if depth == Some(distance) {
                truncated = true;
                continue;
            }
            for &edge in edges {
                let distance = distance + 1;
                links.push((edge, distance));
                let next = field(edge, to);
                if !visited.insert(next) {
                    continue;
                }
                queue.push_back((next, distance));
                if let Some(columns) = members.as_ref().and_then(|groups| groups.get(next))
                    && matches!(labels.kind(next), "view" | "matview")
                {
                    let mut included = Vec::new();
                    for &row in columns {
                        let column = field(row, "id");
                        if visited.insert(column) {
                            queue.push_back((column, distance));
                            included.push(named_endpoint(column));
                        }
                    }
                    if !included.is_empty() {
                        scope_expansions.push(Expansion {
                            columns: included,
                            distance,
                            object_id: next,
                            object_name: labels.endpoint(next),
                        });
                    }
                }
            }
        }
        (links, truncated, false)
    };

    drop(adjacency);
    let mut report = json!({
        "database": field(snapshot, "database"),
        "direction": direction,
        "depth": depth,
        "truncated": truncated,
    });
    report["diagnostics"] = diagnostics;
    if let Some(id) = destination {
        report["destination"] = json!(named_endpoint(id));
        report["found"] = json!(found);
    }
    if options.object_scope {
        report["objectScope"] = json!(true);
        report["scopeExpansions"] = Value::Null;
    }
    let mut selected = selected.to_value();
    if column {
        let owner = field(&selected, "objectId");
        report["ownerName"] = json!(labels.endpoint(owner));
        report["ownerSelector"] = json!(format!("@id:{}", json_string(owner)));
    } else {
        selected.as_object_mut().unwrap().remove("detail");
    }
    report[subject] = selected;
    if !json_output {
        return Ok(text_report(
            &report,
            &scope,
            &scope_expansions,
            &links,
            &labels,
        ));
    }
    let mut links = links.into_iter().map(|(edge, distance)| {
        let mut link = edge.to_value();
        link["sourceName"] = Value::String(labels.endpoint(field(edge, "source")));
        link["targetName"] = Value::String(labels.endpoint(field(edge, "target")));
        link["distance"] = json!(distance);
        link
    });
    // Keep the report's key order without building JSON trees for large arrays.
    report["links"] = Value::Null;
    report["scope"] = Value::Null;
    let mut out = vec![b'{'];
    for (i, (key, value)) in report.as_object().unwrap().iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, key).unwrap();
        out.push(b':');
        match key.as_str() {
            "links" => serde_json::Serializer::new(&mut out).collect_seq(&mut links),
            "scope" => serde_json::Serializer::new(&mut out)
                .collect_seq(scope.iter().copied().map(named_endpoint)),
            "scopeExpansions" => serde_json::to_writer(&mut out, &scope_expansions),
            _ => serde_json::to_writer(&mut out, value),
        }
        .unwrap();
    }
    out.extend_from_slice(b"}\n");
    Ok(String::from_utf8(out).unwrap())
}

fn shortest_path<'a, 'data>(
    mut queue: VecDeque<(&'a str, usize)>,
    adjacency: &HashMap<&'a str, Vec<&'a Node<'data>>>,
    from: &str,
    to: &str,
    destination: &str,
    depth: Option<usize>,
) -> (Option<Vec<&'a Node<'data>>>, bool) {
    let mut predecessors: HashMap<_, Option<&Node<'_>>> =
        queue.iter().map(|&(id, _)| (id, None)).collect();
    let mut truncated = false;
    while let Some((mut id, distance)) = queue.pop_front() {
        if id == destination {
            let mut path = Vec::with_capacity(distance);
            while let Some(edge) = predecessors[id] {
                path.push(edge);
                id = field(edge, from);
            }
            path.reverse();
            return (Some(path), false);
        }
        for &edge in adjacency.get(id).into_iter().flatten() {
            let next = field(edge, to);
            if let Entry::Vacant(previous) = predecessors.entry(next) {
                if depth == Some(distance) {
                    truncated = true;
                } else {
                    previous.insert(Some(edge));
                    queue.push_back((next, distance + 1));
                }
            }
        }
    }
    (None, truncated)
}

fn text_report(
    report: &Value,
    scope: &[&str],
    expansions: &[Expansion<'_>],
    links: &[(&Node<'_>, usize)],
    labels: &Labels<'_, Node<'_>>,
) -> String {
    let direction = field(report, "direction");
    let diagnostics = &report["diagnostics"];
    let depth = report["depth"].as_u64().map_or_else(
        || "all reachable".to_owned(),
        |depth| format!("depth {depth}"),
    );
    let mut out = format!(
        "Impact for {} ({direction}, {depth})\n",
        text(&labels.endpoint(scope[0]))
    );
    if report["column"].is_object() {
        writeln!(out, "Exact column of {}.", text(field(report, "ownerName"))).unwrap();
    } else {
        writeln!(
            out,
            "Scope includes the object, its columns, and direct children ({} endpoints).",
            scope.len()
        )
        .unwrap();
    }
    if report["objectScope"] == true {
        writeln!(
            out,
            "Object scope broadens reached views and materialized views to their columns at the same depth."
        )
        .unwrap();
        for expansion in expansions {
            let columns: Vec<_> = expansion
                .columns
                .iter()
                .map(|column| text(&column.name))
                .collect();
            writeln!(
                out,
                "  At depth {}, object scope widened {} to {}.",
                expansion.distance,
                text(&expansion.object_name),
                columns.join(", ")
            )
            .unwrap();
        }
    }
    if report["destination"].is_object() {
        let destination = text(field(&report["destination"], "name"));
        if report["found"] == true {
            if links.is_empty() {
                writeln!(
                    out,
                    "Destination {destination} is a starting endpoint (0 hops)."
                )
                .unwrap();
            } else {
                let distance = links.len();
                let hops = if distance == 1 { "hop" } else { "hops" };
                writeln!(
                    out,
                    "Shortest recorded path to {destination} ({distance} {hops})."
                )
                .unwrap();
            }
        } else if report["truncated"] == true {
            writeln!(out, "No recorded path to {destination} within {depth}.").unwrap();
        } else {
            writeln!(out, "No recorded path to {destination}.").unwrap();
        }
    } else if links.is_empty() {
        writeln!(out, "No recorded {direction} relationships.").unwrap();
        if let Some(owner_selector) = report["ownerSelector"].as_str() {
            let selector = owner_selector.replace('\'', "'\\''");
            writeln!(
                out,
                "Inspect the owning object separately with --object '{selector}' --direction {direction}"
            )
            .unwrap();
        }
    }
    for &(edge, distance) in links {
        writeln!(
            out,
            "  {distance}. {} {} {} [{}]",
            text(&labels.endpoint(field(edge, "source"))),
            field(edge, "kind"),
            text(&labels.endpoint(field(edge, "target"))),
            field(edge, "provenance")
        )
        .unwrap();
    }
    if report["truncated"] == true {
        writeln!(
            out,
            "More recorded relationships exist beyond depth {}.",
            report["depth"]
        )
        .unwrap();
    }
    if let Some(notice) = diagnostics["notice"].as_str() {
        writeln!(out, "{notice}").unwrap();
        return out;
    }
    let warnings = &diagnostics["warningCount"];
    let unresolved = &diagnostics["unresolvedCount"];
    writeln!(
        out,
        "Snapshot-wide diagnostics: {warnings} warning{}, {unresolved} unresolved SQL reference{}.",
        if warnings == 1 { "" } else { "s" },
        if unresolved == 1 { "" } else { "s" }
    )
    .unwrap();
    for diagnostic in rows(diagnostics, "unresolved") {
        writeln!(
            out,
            "  {}: {} ({})",
            text(field(diagnostic, "ownerName")),
            text(field(diagnostic, "identifier")),
            text(field(diagnostic, "reason"))
        )
        .unwrap();
        for candidate in rows(diagnostic, "candidates") {
            let suffix = if candidate["inScope"] == true {
                " [in scope]"
            } else {
                ""
            };
            writeln!(
                out,
                "    Possible target: {}{suffix}",
                text(field(candidate, "name"))
            )
            .unwrap();
        }
    }
    out
}
