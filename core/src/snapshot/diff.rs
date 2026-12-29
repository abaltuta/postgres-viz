use super::{JsonValue, Node, field, number, read_validated, rows};
use crate::wire::json_string;
use serde::Serialize;
use serde_json::json;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::io::Write;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
struct ObjectName<'a> {
    schema: &'a str,
    kind: &'a str,
    name: &'a str,
}

impl<'a> ObjectName<'a> {
    fn new(row: &'a Node<'_>) -> Self {
        Self {
            schema: field(row, "schema"),
            kind: field(row, "kind"),
            name: field(row, "name"),
        }
    }
}

impl fmt::Display for ObjectName<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{} {}.{}",
            self.kind,
            json_string(self.schema),
            json_string(self.name)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
struct Object<'a> {
    #[serde(flatten)]
    name: ObjectName<'a>,
    parent: Option<ObjectName<'a>>,
}

impl fmt::Display for Object<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.name)?;
        if let Some(parent) = self.parent {
            write!(out, " on {parent}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct ColumnName<'a> {
    owner: &'a Object<'a>,
    name: &'a str,
}

impl fmt::Display for ColumnName<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}.{}", self.owner, json_string(self.name))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
struct Column<'a> {
    #[serde(flatten)]
    name: ColumnName<'a>,
    data_type: &'a str,
    position: i64,
}

impl fmt::Display for Column<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{} {} (position {})",
            self.name,
            json_string(self.data_type),
            self.position
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(untagged)]
enum Endpoint<'a> {
    Object(&'a Object<'a>),
    Column(ColumnName<'a>),
}

impl fmt::Display for Endpoint<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Object(object) => object.fmt(out),
            Self::Column(column) => column.fmt(out),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Relationship<'a> {
    source: Endpoint<'a>,
    target: Endpoint<'a>,
    kind: &'a str,
    provenance: &'a str,
    constraint: Option<&'a Object<'a>>,
    position: Option<i64>,
}

impl fmt::Display for Relationship<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            out,
            "{} {} -> {} ({})",
            self.kind, self.source, self.target, self.provenance
        )?;
        if let Some(constraint) = self.constraint {
            write!(out, " via {constraint}")?;
        }
        if let Some(position) = self.position {
            write!(out, " (position {position})")?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Coverage {
    definitions: usize,
    warnings: Option<usize>,
    unresolved: Option<usize>,
}

impl Coverage {
    fn new(snapshot: &Node<'_>, definitions: usize) -> Self {
        let warnings = rows(&snapshot["diagnostics"], "warnings").len();
        let unresolved = rows(&snapshot["diagnostics"], "unresolved").len();
        let recorded = super::diagnostics_known(snapshot);
        Self {
            definitions,
            warnings: recorded.then_some(warnings),
            unresolved: recorded.then_some(unresolved),
        }
    }
}

impl fmt::Display for Coverage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = |n: Option<usize>| n.map_or_else(|| "unknown".into(), |n| n.to_string());
        write!(
            out,
            "{} definitions, {} warnings, {} unresolved references",
            self.definitions,
            count(self.warnings),
            count(self.unresolved)
        )
    }
}

struct Graph<'a> {
    objects: BTreeSet<&'a Object<'a>>,
    columns: Vec<Column<'a>>,
    relationships: Vec<Relationship<'a>>,
    definitions: HashMap<&'a Object<'a>, &'a str>,
}

impl<'a> Graph<'a> {
    fn index_objects(snapshot: &'a Node<'_>) -> HashMap<&'a str, Object<'a>> {
        let object_rows = rows(snapshot, "objects");
        let mut objects_by_id: HashMap<_, _> = object_rows
            .iter()
            .map(|row| {
                let object = Object {
                    name: ObjectName::new(row),
                    parent: None,
                };
                (field(row, "id"), object)
            })
            .collect();
        for row in object_rows {
            if let Some(parent_id) = row["parentId"].as_str() {
                let parent = objects_by_id[parent_id].name;
                objects_by_id.get_mut(field(row, "id")).unwrap().parent = Some(parent);
            }
        }
        objects_by_id
    }

    fn new(
        snapshot: &'a Node<'_>,
        objects_by_id: &'a HashMap<&'a str, Object<'a>>,
        side: &str,
    ) -> Result<Self, String> {
        let objects: BTreeSet<_> = objects_by_id.values().collect();
        if objects.len() != objects_by_id.len() {
            return Err(format!("{side} snapshot has ambiguous object identities"));
        }

        let column_rows = rows(snapshot, "columns");
        let relationship_rows = rows(snapshot, "relationships");
        let index_columns = !relationship_rows.is_empty();
        let mut columns_by_id =
            HashMap::with_capacity(if index_columns { column_rows.len() } else { 0 });
        let mut columns = Vec::with_capacity(column_rows.len());
        for row in column_rows {
            let name = ColumnName {
                owner: &objects_by_id[field(row, "objectId")],
                name: field(row, "name"),
            };
            if index_columns {
                columns_by_id.insert(field(row, "id"), name);
            }
            columns.push(Column {
                name,
                data_type: field(row, "type"),
                position: number(&row["position"]).unwrap(),
            });
        }
        columns.sort_unstable();
        if columns.windows(2).any(|pair| pair[0].name == pair[1].name) {
            return Err(format!("{side} snapshot has ambiguous column identities"));
        }

        let endpoint = |id: &str| match columns_by_id.get(id) {
            Some(&name) => Endpoint::Column(name),
            None => Endpoint::Object(&objects_by_id[id]),
        };
        let mut relationships = Vec::with_capacity(relationship_rows.len());
        for row in relationship_rows {
            let constraint = match row["constraintId"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => Some(objects_by_id.get(id).ok_or_else(|| {
                    format!("{side} snapshot has an unknown relationship constraint")
                })?),
                None => None,
            };
            relationships.push(Relationship {
                source: endpoint(field(row, "source")),
                target: endpoint(field(row, "target")),
                kind: field(row, "kind"),
                provenance: field(row, "provenance"),
                constraint,
                position: number(&row["position"]).filter(|&n| n != 0),
            });
        }

        relationships.sort_unstable();

        let mut definitions: HashMap<_, _> = rows(snapshot, "definitions")
            .iter()
            .map(|row| (&objects_by_id[field(row, "ownerId")], field(row, "sql")))
            .collect();
        // The catalog stores pg_get_constraintdef in detail instead of sql.
        for row in rows(snapshot, "objects") {
            let detail = field(row, "detail");
            if field(row, "kind") == "constraint" && !matches!(detail, "" | "FOREIGN KEY") {
                definitions
                    .entry(&objects_by_id[field(row, "id")])
                    .or_insert(detail);
            }
        }
        Ok(Self {
            objects,
            columns,
            relationships,
            definitions,
        })
    }
}

fn schema_filter<'a>(snapshot: &'a Node<'_>, key: &str) -> Option<BTreeSet<&'a str>> {
    snapshot["schemas"][key]
        .as_array()
        .map(|values| values.iter().map(|v| v.as_str().unwrap()).collect())
}

// Both inputs are sorted. Cancel equal rows one pair at a time to retain duplicates.
fn structural_changes<T: Ord>(
    before: impl IntoIterator<Item = T>,
    after: impl IntoIterator<Item = T>,
    mut add: impl FnMut(&str, &T),
) {
    let mut before = before.into_iter().peekable();
    let mut after = after.into_iter().peekable();
    while let (Some(left), Some(right)) = (before.peek(), after.peek()) {
        match left.cmp(right) {
            Ordering::Less => {
                add("removed", left);
                before.next();
            }
            Ordering::Greater => {
                add("added", right);
                after.next();
            }
            Ordering::Equal => {
                before.next();
                after.next();
            }
        }
    }
    for row in before {
        add("removed", &row);
    }
    for row in after {
        add("added", &row);
    }
}

pub fn diff(
    before: &[u8],
    after: &[u8],
    definitions: bool,
    require_definitions: bool,
    json_output: bool,
) -> Result<(String, bool), String> {
    let definitions = definitions || require_definitions;
    let (before, after) = crate::join(|| read_validated(before), || read_validated(after));
    let before = before.map_err(|_| "invalid before snapshot")?;
    let after = after.map_err(|_| "invalid after snapshot")?;
    if ["include", "exclude"]
        .iter()
        .any(|key| schema_filter(&before, key) != schema_filter(&after, key))
    {
        return Err("snapshots use different schema filters".into());
    }

    let (before_objects, after_objects) = crate::join(
        || Graph::index_objects(&before),
        || Graph::index_objects(&after),
    );
    let (before_graph, after_graph) = crate::join(
        || Graph::new(&before, &before_objects, "before"),
        || Graph::new(&after, &after_objects, "after"),
    );
    let before_graph = before_graph?;
    let after_graph = after_graph?;
    let before_coverage = Coverage::new(&before, before_graph.definitions.len());
    let after_coverage = Coverage::new(&after, after_graph.definitions.len());
    let (before, after) = (before_graph, after_graph);

    let mut report = Report {
        output: Vec::new(),
        json: json_output,
        changed: false,
    };
    if json_output {
        report.output.extend_from_slice(br#"{"changes":["#);
    }
    structural_changes(
        before.objects.iter().copied(),
        after.objects.iter().copied(),
        |action, row| {
            report.push(action, "object", "object", row);
        },
    );
    structural_changes(before.columns, after.columns, |action, row| {
        report.push(action, "column", "column", row);
    });
    structural_changes(before.relationships, after.relationships, |action, row| {
        report.push(action, "relationship", "relationship", row);
    });

    let mut compared = 0;
    let mut unavailable = 0;
    let mut missing = 0;
    if definitions {
        for owner in before.objects.intersection(&after.objects) {
            match (before.definitions.get(owner), after.definitions.get(owner)) {
                (Some(a), Some(b)) => {
                    if require_definitions && (a.trim().is_empty() || b.trim().is_empty()) {
                        return Err("cannot compare an empty definition".into());
                    }
                    compared += 1;
                    if a != b {
                        report.push("changed", "definition", "owner", owner);
                    }
                }
                (None, None) => {
                    if matches!(
                        owner.name.kind,
                        "view" | "matview" | "function" | "procedure" | "index" | "policy"
                    ) {
                        missing += 1;
                    }
                }
                _ => unavailable += 1,
            }
        }
    }

    if require_definitions {
        if unavailable > 0 {
            return Err(format!(
                "cannot compare definitions: {unavailable} shared owners have SQL on only one side"
            ));
        }
        if compared == 0 {
            return Err("no comparable definitions for shared objects".into());
        }
        if missing > 0 {
            return Err(format!(
                "definitions missing on both sides for {missing} shared objects"
            ));
        }
    }

    let mut output = report.output;
    if json_output {
        let coverage = json!({
            "before": before_coverage,
            "after": after_coverage,
            "comparedDefinitions": definitions.then_some(compared),
            "unavailableDefinitions": definitions.then_some(unavailable),
            "missingDefinitions": definitions.then_some(missing),
        });
        writeln!(output, "],\"coverage\":{coverage}}}").unwrap();
    } else {
        if !report.changed {
            output.extend_from_slice(b"No changes.\n");
        }
        writeln!(output, "Before: {before_coverage}").unwrap();
        writeln!(output, "After: {after_coverage}").unwrap();
        if definitions {
            writeln!(
                output,
                "Definitions compared: {compared}. Available on only one side: {unavailable}. Missing on both sides: {missing}."
            )
            .unwrap();
        }
    }
    Ok((String::from_utf8(output).unwrap(), report.changed))
}

struct Report {
    output: Vec<u8>,
    json: bool,
    changed: bool,
}

impl Report {
    fn push(&mut self, action: &str, kind: &str, key: &str, value: impl Serialize + fmt::Display) {
        if self.json {
            if self.changed {
                self.output.push(b',');
            }
            let change = json!({"action": action, "kind": kind, (key): value});
            serde_json::to_writer(&mut self.output, &change).unwrap();
        } else {
            writeln!(self.output, "{action} {kind}: {value}").unwrap();
        }
        self.changed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn snapshot() -> Value {
        json!({
            "format": "postgres-viz", "version": 1,
            "database": "before", "capturedAt": "2026-01-01T00:00:00Z",
            "schemas": {"include": ["a", "b"], "exclude": []},
            "objects": [
                {"id": "t1", "kind": "table", "schema": "a", "name": "b.c"},
                {"id": "t2", "kind": "table", "schema": "a.b", "name": "c"},
                {"id": "p1", "kind": "policy", "schema": "a", "name": "p", "parentId": "t1"},
                {"id": "p2", "kind": "policy", "schema": "a", "name": "p", "parentId": "t2"},
                {"id": "f1", "kind": "function", "schema": "a", "name": "f(int)"},
                {"id": "f2", "kind": "function", "schema": "a", "name": "f(text)"}
            ],
            "columns": [
                {"id": "c1", "objectId": "t1", "name": "x", "type": "int", "position": 1}
            ],
            "relationships": [
                {"id": "r1", "source": "f1", "target": "c1", "kind": "reads", "provenance": "parsed"},
                {"id": "r2", "source": "f1", "target": "c1", "kind": "reads", "provenance": "parsed"}
            ],
            "definitions": [], "evidence": [], "diagnostics": {"warnings": [], "unresolved": []}
        })
    }

    fn compare(before: &Value, after: &Value, definitions: bool) -> (Value, bool) {
        let (output, changed) = diff(
            before.to_string().as_bytes(),
            after.to_string().as_bytes(),
            definitions,
            false,
            true,
        )
        .unwrap();
        (serde_json::from_str(&output).unwrap(), changed)
    }

    #[test]
    fn structural_changes_preserve_order_and_multiplicity() {
        let changes = |before: &[i32], after: &[i32]| {
            let mut out = Vec::new();
            structural_changes(
                before.iter().copied(),
                after.iter().copied(),
                |action, row| {
                    out.push((action.to_owned(), *row));
                },
            );
            out
        };
        assert_eq!(
            changes(&[1, 2, 2, 4], &[1, 1, 2, 3, 3]),
            [
                ("added".into(), 1),
                ("removed".into(), 2),
                ("added".into(), 3),
                ("added".into(), 3),
                ("removed".into(), 4)
            ]
        );
        assert_eq!(changes(&[], &[1]), [("added".into(), 1)]);
        assert_eq!(changes(&[1], &[]), [("removed".into(), 1)]);
    }

    #[test]
    fn matches_names_across_order_ids_and_filter_order() {
        let before = snapshot();
        let mut after = before.clone();
        after["database"] = json!("after");
        after["schemas"]["include"] = json!(["b", "a", "b"]);
        for collection in ["objects", "columns", "relationships"] {
            let rows = after[collection].as_array_mut().unwrap();
            rows.reverse();
            for row in rows {
                for key in ["id", "objectId", "parentId", "source", "target"] {
                    if let Some(id) = row[key].as_str() {
                        row[key] = json!(format!("new-{id}"));
                    }
                }
            }
        }
        let (report, changed) = compare(&before, &after, false);
        assert!(!changed);
        assert_eq!(report["changes"], json!([]));
    }

    #[test]
    fn compares_columns_without_relationships() {
        let mut before = snapshot();
        before["relationships"] = json!([]);
        let mut after = before.clone();
        after["columns"][0]["type"] = json!("text");
        let (report, changed) = compare(&before, &after, false);
        assert!(changed);
        assert_eq!(report["changes"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn duplicate_column_names_are_ambiguous_even_with_different_types_and_positions() {
        let before = snapshot().to_string();
        let mut after = snapshot();
        after["columns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"c2","objectId":"t1","name":"x","type":"text","position":2}));
        assert_eq!(
            diff(
                before.as_bytes(),
                after.to_string().as_bytes(),
                false,
                false,
                true
            )
            .unwrap_err(),
            "after snapshot has ambiguous column identities"
        );
    }

    #[test]
    fn reports_one_removed_repeated_relationship_and_old_and_new_column() {
        let before = snapshot();
        let mut after = before.clone();
        after["relationships"].as_array_mut().unwrap().pop();
        after["columns"][0]["type"] = json!("text");
        after["columns"][0]["position"] = json!(2);
        let (report, changed) = compare(&before, &after, false);
        assert!(changed);
        let changes = report["changes"].as_array().unwrap();
        assert_eq!(changes.len(), 3);
        assert!(changes.iter().any(|change| {
            change["action"] == "removed"
                && change["column"]["dataType"] == "int"
                && change["column"]["position"] == 1
        }));
        assert!(changes.iter().any(|change| {
            change["action"] == "added"
                && change["column"]["dataType"] == "text"
                && change["column"]["position"] == 2
        }));
        assert!(changes.iter().any(|change| {
            change["action"] == "removed" && change["relationship"]["kind"] == "reads"
        }));
    }

    #[test]
    fn compares_only_available_definitions_and_reports_counts_without_text() {
        let mut before = snapshot();
        before["definitions"] = json!([{"ownerId": "f1", "sql": "before-private"}]);
        let mut after = snapshot();
        after["diagnostics"]["warnings"] = json!(["warning-private"]);
        let (report, changed) = compare(&before, &after, true);
        assert!(!changed);
        assert_eq!(report["coverage"]["unavailableDefinitions"], 1);
        // The second function and both policies lack SQL on both sides.
        assert_eq!(report["coverage"]["missingDefinitions"], 3);
        assert!(compare(&before, &after, false).0["coverage"]["missingDefinitions"].is_null());
        assert_eq!(report["coverage"]["after"]["warnings"], 1);
        assert!(!report.to_string().contains("-private"));

        after["definitions"] = json!([{"ownerId": "f1", "sql": "after-private"}]);
        assert!(!compare(&before, &after, false).1);
        let (report, changed) = compare(&before, &after, true);
        assert!(changed);
        assert_eq!(report["changes"][0]["kind"], "definition");
        assert_eq!(report["changes"][0]["owner"]["name"], "f(int)");
        assert_eq!(report["coverage"]["comparedDefinitions"], 1);
        assert!(!report.to_string().contains("-private"));
    }

    #[test]
    fn compares_constraint_order_without_exposing_constraint_text() {
        let mut before = snapshot();
        before["objects"][2]["kind"] = json!("constraint");
        before["objects"][2]["detail"] = json!("PRIMARY KEY (company, id)");
        let mut after = before.clone();
        after["objects"][2]["detail"] = json!("PRIMARY KEY (id, company)");
        assert!(!compare(&before, &after, false).1);
        let (report, changed) = compare(&before, &after, true);
        assert!(changed);
        assert_eq!(report["changes"][0]["owner"]["name"], "p");
        assert!(!report.to_string().contains("PRIMARY KEY"));
    }

    #[test]
    fn compares_explicit_routine_kinds_and_normalizes_optional_relationship_fields() {
        let mut before = snapshot();
        before["definitions"] = json!([{"ownerId":"f1","sql":"CREATE PROCEDURE f(int)"}]);
        let mut after = before.clone();
        after["relationships"][0]["position"] = json!(0);
        after["relationships"][0]["constraintId"] = json!("");
        assert!(!compare(&before, &after, true).1);
        after["objects"][4]["kind"] = json!("procedure");
        assert!(compare(&before, &after, true).1);
    }

    #[test]
    fn validation_errors_omit_raw_snapshot_data() {
        let mut invalid = snapshot();
        invalid["objects"][0]["id"] = json!("invalid-private");
        invalid["objects"][0]["kind"] = json!("unsupported");
        let error = diff(
            invalid.to_string().as_bytes(),
            snapshot().to_string().as_bytes(),
            false,
            false,
            false,
        )
        .unwrap_err();
        assert!(error.contains("before"));
        assert!(!error.contains("invalid-private"));
        assert_eq!(
            diff(b"{", b"{", false, false, false).unwrap_err(),
            "invalid before snapshot"
        );
    }
}
