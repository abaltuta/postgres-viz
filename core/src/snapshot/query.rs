use super::{Node, field, rows, selectors::*};
use crate::wire::{json_string, value::JsonValue};
use serde::Serialize;
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::{LazyLock, OnceLock};

fn fold<'a>(s: &'a str, out: &'a mut String) -> &'a str {
    if s.is_ascii() {
        if !s.bytes().any(|b| b.is_ascii_uppercase()) {
            return s;
        }
        out.clear();
        out.push_str(s);
        out.make_ascii_lowercase();
        return out;
    }
    out.clear();
    // Unicode 15 default case folding, shared with the viewer.
    static FOLDS: LazyLock<HashMap<char, &'static str>> =
        LazyLock::new(|| serde_json::from_str(include_str!("case-fold.json")).unwrap());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if let Some(mapping) = FOLDS.get(&c) {
            out.push_str(mapping);
        } else {
            out.push(c);
        }
    }
    out
}

pub(super) struct Labels<'a, V> {
    snapshot: &'a V,
    objects: HashMap<&'a str, &'a V>,
    columns: OnceLock<HashMap<&'a str, &'a V>>,
}

impl<'a, V: JsonValue> Labels<'a, V> {
    pub(super) fn new(snapshot: &'a V) -> Self {
        Self {
            snapshot,
            columns: OnceLock::new(),
            objects: rows(snapshot, "objects")
                .iter()
                .map(|o| (field(o, "id"), o))
                .collect(),
        }
    }

    pub(super) fn kind(&self, id: &str) -> &str {
        self.objects.get(id).map_or("column", |o| field(*o, "kind"))
    }

    fn label(&self, row: &V, column: Option<&str>) -> String {
        let kind = field(row, "kind");
        let name = field(row, "name");
        let (raw, args) = signature(kind, name);
        let schema = field(row, "schema");
        let suffix = column.map_or(0, |name| name.len() + 1);
        let mut label = String::with_capacity(schema.len() + name.len() + 1 + suffix);
        match row["parentId"].as_str().and_then(|id| self.objects.get(id)) {
            Some(&parent) if matches!(kind, "constraint" | "trigger" | "policy") => {
                push_identifier(&mut label, field(parent, "schema"));
                push_qualified_name(&mut label, field(parent, "name"));
            }
            _ => push_identifier(&mut label, schema),
        }
        push_qualified_name(&mut label, raw);
        label.push_str(args);
        if let Some(column) = column {
            push_qualified_name(&mut label, column);
        }
        label
    }

    fn columns(&self) -> &HashMap<&'a str, &'a V> {
        self.columns.get_or_init(|| {
            rows(self.snapshot, "columns")
                .iter()
                .map(|column| (field(column, "id"), column))
                .collect()
        })
    }

    pub(super) fn endpoint(&self, id: &str) -> String {
        if let Some(&object) = self.objects.get(id) {
            return self.label(object, None);
        }
        let column = self.columns()[id];
        let parent = self.objects[field(column, "objectId")];
        self.label(parent, Some(field(column, "name")))
    }
}

fn push_qualified_name(label: &mut String, name: &str) {
    label.push('.');
    push_identifier(label, name);
}

pub(super) fn find(s: &impl JsonValue, query: &str) -> Result<String, String> {
    if query.is_empty() {
        return Err("find requires --file and one non-empty search term".into());
    }
    let labels = Labels::new(s);
    let mut folded_query = String::new();
    let term = fold(query, &mut folded_query);
    let mut folded = String::new();
    let mut matches = Vec::new();
    for row in rows(s, "objects") {
        let label = labels.label(row, None);
        if fold(&label, &mut folded).contains(term)
            || fold(field(row, "name"), &mut folded).contains(term)
        {
            matches.push((label, field(row, "kind"), field(row, "id")));
        }
    }
    for columns in rows(s, "columns").chunk_by(|a, b| field(a, "objectId") == field(b, "objectId"))
    {
        let mut label = labels.endpoint(field(&columns[0], "objectId"));
        let prefix = label.len();
        for column in columns {
            let name = field(column, "name");
            label.truncate(prefix);
            push_qualified_name(&mut label, name);
            // The label already contains the full column name unless quotes were doubled.
            if fold(&label, &mut folded).contains(term)
                || name.contains('"') && fold(name, &mut folded).contains(term)
            {
                matches.push((label.clone(), "column", field(column, "id")));
            }
        }
    }
    matches.sort_unstable();
    if matches.is_empty() {
        return Ok("No matching objects or columns.\n".to_owned());
    }
    let mut out = String::new();
    // A column and a constraint can share a label. The CLI flag distinguishes them.
    for group in matches.chunk_by(|a, b| a.0 == b.0 && (a.1 == "column") == (b.1 == "column")) {
        for (selector, kind, id) in group {
            if group.len() > 1 {
                writeln!(out, "{kind}\t@id:{}", json_string(id)).unwrap();
            } else if selector.chars().any(char::is_control) {
                writeln!(out, "{kind}\t@{}", json_string(selector)).unwrap();
            } else {
                writeln!(out, "{kind}\t{selector}").unwrap();
            }
        }
    }
    Ok(out)
}

pub(super) fn text(value: &str) -> Cow<'_, str> {
    if value.chars().any(char::is_control) {
        Cow::Owned(json_string(value))
    } else {
        Cow::Borrowed(value)
    }
}

pub(super) fn decode_selector(selector: &str) -> Result<Cow<'_, str>, String> {
    if let Some(raw) = selector.strip_prefix('@')
        && !raw.starts_with("id:")
    {
        return serde_json::from_str(raw)
            .map(Cow::Owned)
            .map_err(|_| "invalid escaped selector".into());
    }
    Ok(Cow::Borrowed(selector))
}

impl<'a, V: JsonValue> Labels<'a, V> {
    pub(super) fn resolve(
        &self,
        selector: &str,
        column: bool,
        worker_path: &std::path::Path,
    ) -> Result<&'a V, String> {
        let s = self.snapshot;
        let kind = if column { "column" } else { "object" };
        let missing = || format!("{kind} not found: {selector}");
        if let Some(raw) = selector.strip_prefix("@id:") {
            let id = serde_json::from_str::<String>(raw)
                .ok()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| format!("invalid {kind} ID selector"))?;
            return if column {
                rows(s, "columns").iter().find(|c| field(*c, "id") == id)
            } else {
                self.objects.get(id.as_str()).copied()
            }
            .ok_or_else(missing);
        }
        if column {
            let mut names = column_names(selector, worker_path)?;
            let lookup = |[schema, table, column]: &[String; 3]| {
                let mut matches = rows(s, "columns").iter().filter(|&c| {
                    if field(c, "name") != column {
                        return false;
                    }
                    let parent = self.objects[field(c, "objectId")];
                    field(parent, "schema") == schema && field(parent, "name") == table
                });
                let first = matches.next();
                if matches.next().is_some() {
                    return Err(format!("ambiguous column label {}", json_string(selector)));
                }
                Ok(first)
            };
            let mut found = lookup(&names)?;
            if found.is_none() && names.iter().any(|name| name.len() > 63) {
                for name in &mut names {
                    name.truncate(name.floor_char_boundary(63));
                }
                found = lookup(&names)?;
            }
            return found.ok_or_else(missing);
        }
        let quoted = selector.contains('"');
        let mut matches = rows(s, "objects")
            .iter()
            .filter(|&o| quoted || selector.ends_with(field(o, "name")))
            .filter(|o| self.label(o, None) == selector);
        let object = matches.next().ok_or_else(missing)?;
        if let Some(other) = matches.next() {
            return Err(format!(
                "ambiguous object label {} ({} and {})",
                json_string(selector),
                field(object, "kind"),
                field(other, "kind")
            ));
        }
        Ok(object)
    }
}

struct Report<'a> {
    labels: Labels<'a, Node<'a>>,
    definitions: HashMap<&'a str, &'a str>,
    evidence: HashMap<&'a str, Vec<&'a Node<'a>>>,
}

#[derive(Serialize)]
struct Evidence<'a> {
    #[serde(flatten)]
    row: &'a Node<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    definition: Option<&'a str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Hop<'a> {
    #[serde(flatten)]
    edge: &'a Node<'a>,
    source_name: String,
    target_name: String,
    evidence: Vec<Evidence<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    definition: Option<&'a str>,
}

impl<'a> Report<'a> {
    fn hop(&self, edge: &'a Node<'a>) -> Hop<'a> {
        let source = field(edge, "source");
        let items = self.evidence.get(field(edge, "id"));
        let definition = if items.is_none_or(Vec::is_empty) && field(edge, "kind") == "selects" {
            self.labels
                .columns()
                .get(source)
                .and_then(|column| self.definitions.get(field(*column, "objectId")))
                .copied()
        } else {
            None
        };
        let evidence = items
            .into_iter()
            .flatten()
            .map(|&row| Evidence {
                row,
                definition: if field(row, "snippet").is_empty() {
                    self.definitions.get(field(row, "ownerId")).copied()
                } else {
                    None
                },
            })
            .collect();
        Hop {
            edge,
            source_name: self.labels.endpoint(source),
            target_name: self.labels.endpoint(field(edge, "target")),
            evidence,
            definition,
        }
    }
}

fn text_path(out: &mut Vec<u8>, path: &[&Hop<'_>]) {
    use std::io::Write;
    for (i, h) in path.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(b"  /  ");
        }
        write!(
            out,
            "{} {} {} [{}]",
            text(&h.source_name),
            field(h.edge, "kind"),
            text(&h.target_name),
            field(h.edge, "provenance")
        )
        .unwrap();
    }
    out.push(b'\n');
    for h in path {
        if let Some(sql) = h.definition {
            writeln!(out, "  {sql}").unwrap();
        }
        for e in &h.evidence {
            let sql = e.definition.unwrap_or_else(|| field(e.row, "snippet"));
            writeln!(out, "  {sql}").unwrap();
        }
    }
}

pub(super) fn edge_fields(direction: &str) -> Result<(&'static str, &'static str), String> {
    match direction {
        "incoming" => Ok(("target", "source")),
        "outgoing" => Ok(("source", "target")),
        _ => Err("--direction must be incoming or outgoing".into()),
    }
}

pub(super) fn refs(
    s: &Node<'_>,
    worker_path: &std::path::Path,
    selector: &str,
    column: bool,
    direction: &str,
    depth: usize,
    json_output: bool,
) -> Result<String, String> {
    let selector = decode_selector(selector)?;
    if selector.is_empty() {
        return Err("refs requires exactly one of --column or --object".into());
    }
    let (from, to) = edge_fields(direction)?;
    if !matches!(depth, 1 | 2) {
        return Err("--depth must be 1 or 2".into());
    }
    let labels = Labels::new(s);
    let selected = labels.resolve(&selector, column, worker_path)?;
    let id = field(selected, "id");
    let relationships = rows(s, "relationships");
    let mut first_edges = Vec::new();
    let mut second_edges: HashMap<_, Vec<_>> = HashMap::new();
    for edge in relationships {
        if field(edge, from) != id {
            continue;
        }
        first_edges.push(edge);
        if depth == 2 && field(edge, to) != id {
            second_edges.entry(field(edge, to)).or_default();
        }
    }
    if !second_edges.is_empty() {
        for edge in relationships {
            let next = field(edge, from);
            if let Some(edges) = second_edges.get_mut(next) {
                let target = field(edge, to);
                if target != next && target != id {
                    edges.push(edge);
                }
            }
        }
    }

    use std::io::Write;
    let mut out = Vec::new();
    if json_output {
        let subject = if column { "column" } else { "object" };
        write!(
            out,
            "{{\"database\":{},\"{subject}\":{},\"paths\":[",
            json_string(field(s, "database")),
            serde_json::to_string(selected).unwrap()
        )
        .unwrap();
        if first_edges.is_empty() {
            out.extend_from_slice(b"]}\n");
            return Ok(String::from_utf8(out).unwrap());
        }
    } else if first_edges.is_empty() {
        return Ok(format!("No recorded {direction} references.\n"));
    }

    let definitions = rows(s, "definitions")
        .iter()
        .map(|d| (field(d, "ownerId"), field(d, "sql")))
        .filter(|(_, sql)| !sql.is_empty())
        .collect();
    let mut evidence = HashMap::new();
    let proofs = rows(s, "evidence");
    if !proofs.is_empty() {
        evidence.reserve(first_edges.len());
        for &edge in first_edges.iter().chain(second_edges.values().flatten()) {
            evidence.insert(field(edge, "id"), Vec::new());
        }
        for e in proofs {
            if let Some(items) = evidence.get_mut(field(e, "relationshipId")) {
                items.push(e);
            }
        }
    }
    let report = Report {
        labels,
        definitions,
        evidence,
    };
    if !json_output {
        writeln!(out, "{}", text(&report.labels.endpoint(id))).unwrap();
    }
    let mut separator = "";
    let mut emit = |path: &[&Hop<'_>]| {
        if json_output {
            out.extend_from_slice(separator.as_bytes());
            separator = ",";
            serde_json::to_writer(&mut out, path).unwrap();
        } else {
            text_path(&mut out, path);
        }
    };
    for edge in first_edges {
        let first = report.hop(edge);
        emit(&[&first]);
        for &other in second_edges.get(field(edge, to)).into_iter().flatten() {
            emit(&[&first, &report.hop(other)]);
        }
    }
    if json_output {
        out.extend_from_slice(b"]}\n");
    }
    Ok(String::from_utf8(out).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn find_keeps_column_labels_across_interleaved_owners() {
        let snapshot = json!({
            "objects": [
                {"id":"a","schema":"s","name":"orders","kind":"table"},
                {"id":"b","schema":"s","name":"items","kind":"table"}
            ],
            "columns": [
                {"id":"1","objectId":"a","name":"description"},
                {"id":"2","objectId":"a","name":"id"},
                {"id":"3","objectId":"b","name":"sku"},
                {"id":"4","objectId":"a","name":"amount"}
            ]
        });
        assert_eq!(
            find(&snapshot, "s.").unwrap(),
            "table\ts.items\ncolumn\ts.items.sku\ntable\ts.orders\ncolumn\ts.orders.amount\ncolumn\ts.orders.description\ncolumn\ts.orders.id\n"
        );
    }

    #[test]
    fn find_matches_folded_labels_and_raw_quoted_names() {
        let snapshot = json!({
            "objects": [
                {"id": "first", "schema": "s", "name": "Straße", "kind": "table"},
                {"id": "second", "schema": "s", "name": "Straße", "kind": "view"},
                {"id": "third", "schema": "s", "name": "plain", "kind": "table"},
            ],
            "columns": [
                {"id": "c", "objectId": "first", "name": "Ä\"b"},
                {"id": "d", "objectId": "third", "name": "short"},
            ],
        });
        let column = "column\ts.\"Straße\".\"Ä\"\"b\"\n";
        assert_eq!(find(&snapshot, "STRASSE\".\"ä\"\"").unwrap(), column);
        assert_eq!(find(&snapshot, "ä\"B").unwrap(), column);
        assert_eq!(
            find(&snapshot, "strasse").unwrap(),
            format!("table\t@id:\"first\"\nview\t@id:\"second\"\n{column}")
        );
    }
}
