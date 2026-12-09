use super::{field, rows, selectors::*};
use crate::wire::{Record, json_string};
use caseless::Caseless;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write;
use unicode_general_category::{GeneralCategory, get_general_category};

// Go 1.26 and the viewer use Unicode 15. caseless also covers characters
// assigned in Unicode 16, which were still uncased in the snapshot tools.
fn fold(s: &str) -> String {
    if s.is_ascii() {
        return s.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if get_general_category(c) == GeneralCategory::Unassigned {
            out.push(c);
        } else {
            out.extend(std::iter::once(c).default_case_fold());
        }
    }
    out
}

struct Labels<'a> {
    names: HashMap<&'a str, String>,
    objects: HashMap<&'a str, &'a Value>,
}

impl<'a> Labels<'a> {
    fn new(snapshot: &'a Value) -> Self {
        let objects: HashMap<_, _> = rows(snapshot, "objects")
            .iter()
            .map(|o| (field(o, "id"), o))
            .collect();
        let mut names = HashMap::with_capacity(objects.len() + rows(snapshot, "columns").len());
        for (&id, &o) in &objects {
            let kind = field(o, "kind");
            let name = field(o, "name");
            let (raw, args) = if matches!(kind, "procedure" | "function") {
                signature(name)
            } else {
                (name, "")
            };
            let prefix = match o["parentId"].as_str().and_then(|id| objects.get(id)) {
                Some(&parent) if matches!(kind, "constraint" | "trigger" | "policy") => format!(
                    "{}.{}",
                    identifier(field(parent, "schema")),
                    identifier(field(parent, "name"))
                ),
                _ => identifier(field(o, "schema")),
            };
            names.insert(id, format!("{prefix}.{}{args}", identifier(raw)));
        }
        for c in rows(snapshot, "columns") {
            names.insert(
                field(c, "id"),
                format!(
                    "{}.{}",
                    names[field(c, "objectId")],
                    identifier(field(c, "name"))
                ),
            );
        }
        Self { names, objects }
    }
}

pub fn find(s: &Value, query: &str) -> Result<String, String> {
    if query.is_empty() {
        return Err("find requires --file and one non-empty search term".into());
    }
    let labels = Labels::new(s);
    let mut duplicates = HashMap::new();
    for &id in labels.objects.keys() {
        *duplicates.entry(&labels.names[id]).or_insert(0) += 1;
    }
    let term = fold(query);
    let mut matches = Vec::new();
    for collection in ["objects", "columns"] {
        for r in rows(s, collection) {
            let id = field(r, "id");
            let label = &labels.names[id];
            if !fold(label).contains(&term) && !fold(field(r, "name")).contains(&term) {
                continue;
            }
            let kind = if collection == "columns" {
                "column"
            } else {
                field(r, "kind")
            };
            let selector = if collection == "objects" && duplicates[label] > 1 {
                format!("@id:{}", quote(id))
            } else {
                label.clone()
            };
            matches.push((selector, kind));
        }
    }
    matches.sort_unstable();
    if matches.is_empty() {
        return Ok("No matching objects or columns.\n".to_owned());
    }
    let mut out = String::new();
    for (selector, kind) in matches {
        if selector.contains(['\t', '\r', '\n']) {
            writeln!(out, "{kind}\t@{}", quote(&selector)).unwrap();
        } else {
            writeln!(out, "{kind}\t{selector}").unwrap();
        }
    }
    Ok(out)
}

fn endpoint<'a>(
    s: &'a Value,
    labels: &Labels<'a>,
    selector: &[u8],
    column: bool,
) -> Result<&'a Value, Vec<u8>> {
    if column {
        let selector = std::str::from_utf8(selector)
            .map_err(|_| "--column expects a SQL-qualified schema.table.column")?;
        let [schema, table, column] = column_names(s, selector)?;
        return rows(s, "columns")
            .iter()
            .rev()
            .find(|&c| {
                let parent = labels.objects[field(c, "objectId")];
                field(parent, "schema") == schema
                    && field(parent, "name") == table
                    && field(c, "name") == column
            })
            .ok_or_else(|| format!("column not found: {selector}").into_bytes());
    }
    let missing = || [b"object not found: ".as_slice(), selector].concat();
    if let Some(raw) = selector.strip_prefix(b"@id:") {
        let id = unquote_bytes(raw)
            .filter(|s| !s.is_empty())
            .ok_or("invalid object ID selector")?;
        let id = std::str::from_utf8(&id).map_err(|_| missing())?;
        return labels.objects.get(id).copied().ok_or_else(missing);
    }
    let mut matches = rows(s, "objects")
        .iter()
        .filter(|&o| labels.names[field(o, "id")].as_bytes() == selector);
    let object = matches.next().ok_or_else(missing)?;
    if let Some(other) = matches.next() {
        return Err(format!(
            "ambiguous object label {} ({} and {})",
            quote(&labels.names[field(object, "id")]),
            field(object, "kind"),
            field(other, "kind")
        )
        .into_bytes());
    }
    Ok(object)
}

struct Report<'a> {
    labels: Labels<'a>,
    definitions: HashMap<&'a str, &'a str>,
    evidence: HashMap<&'a str, Vec<&'a Value>>,
    column_owners: HashMap<&'a str, &'a str>,
}

impl Report<'_> {
    fn hop(&self, edge: &Value) -> Value {
        let mut hop = edge.clone();
        let source = field(edge, "source");
        hop["sourceName"] = json!(self.labels.names[source]);
        hop["targetName"] = json!(self.labels.names[field(edge, "target")]);
        let mut evidence = Vec::new();
        if let Some(items) = self.evidence.get(field(edge, "id")) {
            for &e in items {
                let mut record = e.clone();
                if field(e, "snippet").is_empty()
                    && let Some(&sql) = self.definitions.get(field(e, "ownerId"))
                    && !sql.is_empty()
                {
                    record["definition"] = json!(sql);
                }
                evidence.push(record);
            }
        } else if edge["kind"] == "selects"
            && let Some(sql) = self
                .column_owners
                .get(source)
                .and_then(|owner| self.definitions.get(owner))
            && !sql.is_empty()
        {
            hop["definition"] = json!(sql);
        }
        hop["evidence"] = Value::Array(evidence);
        hop
    }
}

fn text_path(out: &mut String, path: &[&Value]) {
    for (i, &h) in path.iter().enumerate() {
        if i > 0 {
            out.push_str("  /  ");
        }
        write!(
            out,
            "{} {} {} [{}]",
            field(h, "sourceName"),
            field(h, "kind"),
            field(h, "targetName"),
            field(h, "provenance")
        )
        .unwrap();
    }
    out.push('\n');
    for &h in path {
        if let Some(sql) = h["definition"].as_str() {
            writeln!(out, "  {sql}").unwrap();
        }
        for e in rows(h, "evidence") {
            let sql = if e["snippet"] == "" {
                field(e, "definition")
            } else {
                field(e, "snippet")
            };
            writeln!(out, "  {sql}").unwrap();
        }
    }
}

pub fn refs(
    s: &Value,
    selector: &str,
    column: bool,
    direction: &str,
    depth: usize,
    json_output: bool,
) -> Result<String, Vec<u8>> {
    let escaped;
    let bytes = if selector.starts_with('@') && (column || !selector.starts_with("@id:")) {
        escaped = unquote(&selector[1..]).ok_or("invalid escaped selector")?;
        escaped.as_slice()
    } else {
        selector.as_bytes()
    };
    if bytes.is_empty() {
        return Err("refs requires exactly one of --column or --object".into());
    }
    if !matches!(direction, "incoming" | "outgoing") {
        return Err("--direction must be incoming or outgoing".into());
    }
    if !matches!(depth, 1 | 2) {
        return Err("--depth must be 1 or 2".into());
    }
    let labels = Labels::new(s);
    let selected = endpoint(s, &labels, bytes, column)?;
    let id = field(selected, "id");
    let definitions = rows(s, "definitions")
        .iter()
        .map(|d| (field(d, "ownerId"), field(d, "sql")))
        .collect();
    let mut evidence: HashMap<_, Vec<_>> = HashMap::new();
    for e in rows(s, "evidence") {
        evidence
            .entry(field(e, "relationshipId"))
            .or_default()
            .push(e);
    }
    let column_owners = rows(s, "columns")
        .iter()
        .map(|c| (field(c, "id"), field(c, "objectId")))
        .collect();
    let report = Report {
        labels,
        definitions,
        evidence,
        column_owners,
    };
    let mut adjacent: HashMap<_, Vec<_>> = HashMap::new();
    let (from, to) = if direction == "outgoing" {
        ("source", "target")
    } else {
        ("target", "source")
    };
    for edge in rows(s, "relationships") {
        adjacent.entry(field(edge, from)).or_default().push(edge);
    }
    let mut out = String::new();
    if json_output {
        let subject = if column { "column" } else { "object" };
        let record = if column {
            Record::Column
        } else {
            Record::Object
        };
        write!(
            out,
            "{{\"database\":{},\"{subject}\":{},\"paths\":[",
            json_string(field(s, "database")),
            record.json(selected)
        )
        .unwrap();
    } else if adjacent.contains_key(id) {
        writeln!(out, "{}", report.labels.names[id]).unwrap();
    } else {
        return Ok(format!("No recorded {direction} references.\n"));
    }
    for (i, &edge) in adjacent.get(id).into_iter().flatten().enumerate() {
        let first = report.hop(edge);
        let encoded = if json_output {
            if i > 0 {
                out.push(',');
            }
            let encoded = Record::Hop.json(&first);
            write!(out, "[{encoded}]").unwrap();
            encoded
        } else {
            text_path(&mut out, &[&first]);
            String::new()
        };
        let next = field(edge, to);
        if depth == 2 && next != id {
            for &other in adjacent.get(next).into_iter().flatten() {
                let target = field(other, to);
                if target == next || target == id {
                    continue;
                }
                let second = report.hop(other);
                if json_output {
                    write!(out, ",[{encoded},{}]", Record::Hop.json(&second)).unwrap();
                } else {
                    text_path(&mut out, &[&first, &second]);
                }
            }
        }
    }
    if json_output {
        out.push_str("]}\n");
    }
    Ok(out)
}
