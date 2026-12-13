use super::{field, rows, selectors::*};
use crate::wire::{
    Record, json_string,
    value::{JsonValue, Kind},
};
use caseless::Caseless;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use unicode_general_category::{GeneralCategory, get_general_category};

// Go 1.26 and the viewer use Unicode 15. caseless also covers characters
// assigned in Unicode 16, which were still uncased in the snapshot tools.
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
    out.reserve(s.len());
    for c in s.chars() {
        if get_general_category(c) == GeneralCategory::Unassigned {
            out.push(c);
        } else {
            out.extend(std::iter::once(c).default_case_fold());
        }
    }
    out
}

pub(super) struct Labels<'a, V> {
    objects: HashMap<&'a str, &'a V>,
}

impl<'a, V: JsonValue> Labels<'a, V> {
    pub(super) fn new(snapshot: &'a V) -> Self {
        Self {
            objects: rows(snapshot, "objects")
                .iter()
                .map(|o| (field(o, "id"), o))
                .collect(),
        }
    }

    fn object(&self, row: &V) -> String {
        let kind = field(row, "kind");
        let name = field(row, "name");
        let (raw, args) = if matches!(kind, "procedure" | "function") {
            signature(name)
        } else {
            (name, "")
        };
        let schema = field(row, "schema");
        let mut label = String::with_capacity(schema.len() + name.len() + 1);
        match row["parentId"].as_str().and_then(|id| self.objects.get(id)) {
            Some(&parent) if matches!(kind, "constraint" | "trigger" | "policy") => {
                push_identifier(&mut label, field(parent, "schema"));
                push_qualified_name(&mut label, field(parent, "name"));
            }
            _ => push_identifier(&mut label, schema),
        }
        push_qualified_name(&mut label, raw);
        label.push_str(args);
        label
    }

    pub(super) fn endpoint(&self, id: &str, columns: &HashMap<&str, &V>) -> String {
        if let Some(&column) = columns.get(id) {
            let parent = self.objects[field(column, "objectId")];
            let mut label = self.object(parent);
            push_qualified_name(&mut label, field(column, "name"));
            label
        } else {
            self.object(self.objects[id])
        }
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
    let names: HashMap<_, _> = labels
        .objects
        .iter()
        .map(|(&id, &row)| (id, labels.object(row)))
        .collect();
    let mut duplicates = HashMap::new();
    for label in names.values() {
        *duplicates.entry(label.as_str()).or_insert(0) += 1;
    }
    let mut folded_query = String::new();
    let term = fold(query, &mut folded_query);
    let mut folded = String::new();
    let mut matches = Vec::new();
    for row in rows(s, "objects") {
        let id = field(row, "id");
        let label = &names[id];
        if fold(label, &mut folded).contains(term)
            || fold(field(row, "name"), &mut folded).contains(term)
        {
            let selector = if duplicates[label.as_str()] > 1 {
                format!("@id:{}", quote(id))
            } else {
                label.clone()
            };
            matches.push((selector, field(row, "kind")));
        }
    }
    let mut label = String::new();
    for column in rows(s, "columns") {
        let parent = &names[field(column, "objectId")];
        let name = field(column, "name");
        label.clear();
        label.push_str(parent);
        push_qualified_name(&mut label, name);
        if fold(&label, &mut folded).contains(term) || fold(name, &mut folded).contains(term) {
            matches.push((label.clone(), "column"));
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

pub(super) fn selector_bytes(selector: &str, column: bool) -> Result<Cow<'_, [u8]>, Vec<u8>> {
    if selector.starts_with('@') && (column || !selector.starts_with("@id:")) {
        Ok(Cow::Owned(
            unquote(&selector[1..]).ok_or("invalid escaped selector")?,
        ))
    } else {
        Ok(Cow::Borrowed(selector.as_bytes()))
    }
}

pub(super) fn endpoint<'a, V: JsonValue>(
    s: &'a V,
    labels: &Labels<'a, V>,
    selector: &[u8],
    column: bool,
) -> Result<&'a V, Vec<u8>> {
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
    let mut matches = rows(s, "objects").iter().filter_map(|o| {
        let label = labels.object(o);
        (label.as_bytes() == selector).then_some((o, label))
    });
    let (object, label) = matches.next().ok_or_else(missing)?;
    if let Some((other, _)) = matches.next() {
        return Err(format!(
            "ambiguous object label {} ({} and {})",
            quote(&label),
            field(object, "kind"),
            field(other, "kind")
        )
        .into_bytes());
    }
    Ok(object)
}

struct Report<'a, V> {
    labels: Labels<'a, V>,
    definitions: HashMap<&'a str, &'a str>,
    evidence: HashMap<&'a str, Vec<&'a V>>,
    columns: HashMap<&'a str, &'a V>,
}

pub(super) fn output_row(record: Record, row: &impl JsonValue) -> Value {
    Value::Object(
        record
            .fields_with_values(row)
            .filter_map(|(key, value)| {
                let value = match value?.kind() {
                    Kind::String(text) => Value::String(text.to_owned()),
                    Kind::Number(number) => Value::Number(number.clone()),
                    _ => unreachable!("validated reference records contain strings and integers"),
                };
                Some((key.to_owned(), value))
            })
            .collect(),
    )
}

impl<V: JsonValue> Report<'_, V> {
    fn label(&self, id: &str) -> String {
        self.labels.endpoint(id, &self.columns)
    }

    fn hop(&self, edge: &V) -> Value {
        let mut hop = output_row(Record::Relationship, edge);
        let source = field(edge, "source");
        hop["sourceName"] = Value::String(self.label(source));
        hop["targetName"] = Value::String(self.label(field(edge, "target")));
        let mut evidence = Vec::new();
        let items = &self.evidence[field(edge, "id")];
        if !items.is_empty() {
            for &e in items {
                let mut record = output_row(Record::Evidence, e);
                if field(e, "snippet").is_empty()
                    && let Some(&sql) = self.definitions.get(field(e, "ownerId"))
                    && !sql.is_empty()
                {
                    record["definition"] = json!(sql);
                }
                evidence.push(record);
            }
        } else if field(edge, "kind") == "selects"
            && let Some(sql) = self
                .columns
                .get(source)
                .and_then(|column| self.definitions.get(field(*column, "objectId")))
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

pub(super) fn refs(
    s: &impl JsonValue,
    selector: &str,
    column: bool,
    direction: &str,
    depth: usize,
    json_output: bool,
) -> Result<String, Vec<u8>> {
    let bytes = selector_bytes(selector, column)?;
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
    let selected = endpoint(s, &labels, &bytes, column)?;
    let id = field(selected, "id");
    let (from, to) = if direction == "outgoing" {
        ("source", "target")
    } else {
        ("target", "source")
    };
    let relationships = rows(s, "relationships");
    let first_edges: Vec<_> = relationships
        .iter()
        .filter(|edge| field(*edge, from) == id)
        .collect();
    let mut second_edges: HashMap<_, Vec<_>> = HashMap::new();
    if depth == 2 {
        second_edges.extend(
            first_edges
                .iter()
                .map(|&edge| field(edge, to))
                .filter(|&next| next != id)
                .map(|next| (next, Vec::new())),
        );
        if !second_edges.is_empty() {
            for edge in relationships {
                let next = field(edge, from);
                let target = field(edge, to);
                if target != next
                    && target != id
                    && let Some(edges) = second_edges.get_mut(next)
                {
                    edges.push(edge);
                }
            }
        }
    }

    let mut out = String::new();
    if json_output {
        let (subject, record) = if column {
            ("column", Record::Column)
        } else {
            ("object", Record::Object)
        };
        write!(
            out,
            "{{\"database\":{},\"{subject}\":{},\"paths\":[",
            json_string(field(s, "database")),
            record.json(&output_row(record, selected))
        )
        .unwrap();
    }
    if first_edges.is_empty() {
        if json_output {
            out.push_str("]}\n");
            return Ok(out);
        }
        return Ok(format!("No recorded {direction} references.\n"));
    }

    let definitions = rows(s, "definitions")
        .iter()
        .map(|d| (field(d, "ownerId"), field(d, "sql")))
        .collect();
    let mut evidence: HashMap<_, Vec<_>> = first_edges
        .iter()
        .chain(second_edges.values().flatten())
        .map(|&edge| (field(edge, "id"), Vec::new()))
        .collect();
    for e in rows(s, "evidence") {
        if let Some(items) = evidence.get_mut(field(e, "relationshipId")) {
            items.push(e);
        }
    }
    let columns = rows(s, "columns")
        .iter()
        .map(|c| (field(c, "id"), c))
        .collect();
    let report = Report {
        labels,
        definitions,
        evidence,
        columns,
    };
    if !json_output {
        writeln!(out, "{}", report.label(id)).unwrap();
    }
    for (i, edge) in first_edges.into_iter().enumerate() {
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
        for &other in second_edges.get(field(edge, to)).into_iter().flatten() {
            let second = report.hop(other);
            if json_output {
                write!(out, ",[{encoded},{}]", Record::Hop.json(&second)).unwrap();
            } else {
                text_path(&mut out, &[&first, &second]);
            }
        }
    }
    if json_output {
        out.push_str("]}\n");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
