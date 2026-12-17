use super::*;
use crate::catalog::CaptureData;
use crate::snapshot::borrowed::{Node, StringNode, shared_objects};
use crate::wire::{Record, value::JsonValue};
use sqlparser::ast::{
    Distinct, Expr, GroupByExpr, Ident, JoinConstraint, JoinOperator, OrderByKind, OrderBySort,
    SelectItem, SetExpr, Statement, TableFactor,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::{Location, Token};
use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::fmt;
use std::rc::Rc;

#[cfg(test)]
#[path = "../../bench/projection.rs"]
mod bench;

#[test]
fn projection_locations_count_utf16_units_and_clamp_at_line_end() {
    let sql = "😀a🗺é\n東京\n\nend";
    let source = Source::new(sql);
    let mut start = 0;
    for (row, line) in sql.split('\n').enumerate() {
        for col in (0..=line.chars().count() + 2).rev() {
            let prefix = line.chars().take(col).collect::<String>();
            assert_eq!(
                source.position(Location::new(row as u64 + 1, col as u64 + 1)),
                Some(sql[..start + prefix.len()].encode_utf16().count())
            );
        }
        start += line.len() + 1;
    }
    assert_eq!(source.position(Location::new(0, 1)), None);
    assert_eq!(source.position(Location::new(1, 0)), None);
}

fn text<'a>(v: &'a impl JsonValue, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

#[cfg(test)]
fn analyze_values(input: &Capture) -> (Vec<Value>, Vec<Value>) {
    let (edges, proofs) = analyze(input).unwrap();
    (
        edges.into_values().collect(),
        proofs.into_values().collect(),
    )
}

#[test]
fn records_column_reads_and_lineage_for_a_scalar_projection() {
    let input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({"objects":[{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
      "columns":[{"id":"c1","name":"x","objectId":"r1","position":1},{"id":"c2","name":"y","objectId":"r2","position":1}],
      "relationships":[{"id":"selects|r2|c1","source":"r2","target":"c1","kind":"selects","provenance":"catalog"}],
      "definitions":[{"ownerId":"r2","sql":" SELECT x + 1 AS y FROM s.tbl;"}]}),
    };
    let (rels, proofs) = analyze(&input).unwrap();
    let rel = rels.into_nodes().next().unwrap();
    let proof = proofs.into_nodes().next().unwrap();
    assert_eq!(rel["id"].as_str(), Some("selects|c2|c1"));
    assert_eq!(proof["start"].as_i64(), Some(8));
    assert_eq!(proof["end"].as_i64(), Some(9));
}

#[test]
fn distinct_projection_matches_the_resolver_and_distinct_on_defers() {
    let mut input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
            "columns":[{"id":"c1","name":"x","objectId":"r1","position":1},{"id":"c2","name":"y","objectId":"r2","position":1}],
            "relationships":[{"id":"selects|r2|c1","source":"r2","target":"c1","kind":"selects","provenance":"catalog"}],
            "definitions":[{"ownerId":"r2","sql":"SELECT DISTINCT x + 1 AS y FROM s.tbl;"}]
        }),
    };
    let (edges, proofs) = analyze_values(&input);
    let expected = native(&input, ViewAnalysis::NeedsResolver).unwrap();
    assert_eq!(edges, expected.edges);
    assert_eq!(proofs, expected.proofs);

    input.snapshot["definitions"][0]["sql"] =
        json!("SELECT DISTINCT ON (x) x + 1 AS y FROM s.tbl;");
    assert!(analyze(&input).is_none());
}

#[test]
fn simple_order_by_matches_the_resolver_and_other_sorts_defer() {
    let mut input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
            "columns":[{"id":"c1","name":"x","objectId":"r1","position":1},{"id":"c2","name":"x","objectId":"r2","position":1}],
            "relationships":[{"id":"selects|r2|c1","source":"r2","target":"c1","kind":"selects","provenance":"catalog"}],
            "definitions":[{"ownerId":"r2","sql":"SELECT x FROM s.tbl WHERE x > 0 ORDER BY x DESC NULLS LAST;"}]
        }),
    };
    let (edges, proofs) = analyze_values(&input);
    let expected = native(&input, ViewAnalysis::NeedsResolver).unwrap();
    assert_eq!(edges, expected.edges);
    assert_eq!(proofs, expected.proofs);
    assert_eq!(proofs.len(), 3);

    for sql in [
        "SELECT x AS y FROM s.tbl ORDER BY y;",
        "SELECT x FROM s.tbl ORDER BY 1;",
        "SELECT x FROM s.tbl ORDER BY x, x;",
        "SELECT x FROM s.tbl ORDER BY x + 1;",
        "SELECT x FROM s.tbl ORDER BY x USING <;",
        "SELECT x FROM s.tbl ORDER BY y;",
        "SELECT x, x FROM s.tbl ORDER BY x;",
        "SELECT x FROM s.tbl CROSS JOIN s.tbl AS other ORDER BY x;",
    ] {
        input.snapshot["definitions"][0]["sql"] = json!(sql);
        assert!(analyze(&input).is_none(), "{sql}");
    }
}

#[test]
fn compact_projection_reuses_column_ids_and_generates_canonical_ids() {
    let snapshot = json!({
        "objects": [{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
        "columns": [{"id":"cα","name":"x","objectId":"r1","position":1},{"id":"cβ","name":"y","objectId":"r2","position":1}],
        "relationships": [{"id":"custom-id","source":"r2","target":"cα","kind":"selects","provenance":"catalog"}],
        "definitions": [{"ownerId":"r2","sql":"SELECT x + x AS y FROM s.tbl;"}]
    });
    let backing: Rc<str> = Rc::from(snapshot.to_string());
    let input = CaptureData {
        snapshot: crate::snapshot::borrowed::decode_catalog(
            &backing,
            0..backing.len(),
            Record::Snapshot,
        )
        .unwrap(),
        deferred: Default::default(),
        version: 160000,
        metadata: Vec::new(),
    };
    let (edges, proofs) = analyze(&input).unwrap();
    drop(input);
    let mut edges = edges.into_nodes();
    let edge = edges.next().unwrap();
    assert!(edges.next().is_none());
    for (field, id) in [("source", "cβ"), ("target", "cα")] {
        assert_eq!(edge[field].as_str(), Some(id));
        assert!(
            matches!(&edge[field], Node::CatalogString(text, ..) if Rc::ptr_eq(text, &backing))
        );
    }
    assert_eq!(edge["id"].as_str(), Some("selects|cβ|cα"));
    let proofs: Vec<_> = proofs.into_nodes().collect();
    assert_eq!(proofs.len(), 2);
    for (proof, id) in proofs.iter().zip(["e0", "e1"]) {
        assert_eq!(proof["id"].as_str(), Some(id));
        assert_eq!(proof["relationshipId"].as_str(), Some("selects|r2|cα"));
    }
    assert!(matches!(
        (&proofs[0]["id"], &proofs[1]["relationshipId"]),
        (Node::CatalogString(a, ..), Node::CatalogString(b, ..)) if Rc::ptr_eq(a, b)
    ));
}

#[test]
fn joined_columns_and_filter_have_distinct_evidence_and_lineage() {
    let input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[{"id":"a","schema":"s","name":"a","kind":"table"},{"id":"b","schema":"s","name":"b","kind":"table"},{"id":"v","schema":"s","name":"v","kind":"view"}],
            "columns":[{"id":"a_id","objectId":"a","name":"id","position":1},{"id":"b_id","objectId":"b","name":"id","position":1},{"id":"v_id","objectId":"v","name":"id","position":1}],
            "relationships":[{"id":"selects|v|a_id","source":"v","target":"a_id","kind":"selects","provenance":"catalog"},{"id":"selects|v|b_id","source":"v","target":"b_id","kind":"selects","provenance":"catalog"}],
            "definitions":[{"ownerId":"v","sql":"SELECT x.id FROM s.a x JOIN s.b y ON x.id = y.id WHERE y.id > 0;"}]
        }),
    };
    let (rels, proofs) = analyze_values(&input);
    assert_eq!(
        rels.iter().map(|r| &r["target"]).collect::<Vec<_>>(),
        [&json!("a_id")]
    );
    assert_eq!(
        proofs
            .iter()
            .map(|p| text(p, "relationshipId"))
            .collect::<Vec<_>>(),
        [
            "selects|v|a_id",
            "selects|v|b_id",
            "selects|v|a_id",
            "selects|v|b_id"
        ]
    );
}

#[test]
fn interleaved_columns_preserve_projection_order_and_last_name_match() {
    let mut input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[
                {"id":"a","schema":"s","name":"tbl","kind":"table"},
                {"id":"v","schema":"s","name":"v","kind":"view"}
            ],
            "columns":[
                {"id":"a1","objectId":"a","name":"x","position":1},
                {"id":"v1","objectId":"v","name":"x","position":1},
                {"id":"a2","objectId":"a","name":"y","position":2},
                {"id":"v2","objectId":"v","name":"y","position":2},
                {"id":"a3","objectId":"a","name":"x","position":3}
            ],
            "relationships":[
                {"id":"selects|v|a2","source":"v","target":"a2","kind":"selects","provenance":"catalog"},
                {"id":"selects|v|a3","source":"v","target":"a3","kind":"selects","provenance":"catalog"}
            ],
            "definitions":[{"ownerId":"v","sql":"SELECT x, y FROM s.tbl;"}]
        }),
    };
    let interleaved = analyze_values(&input);
    assert_eq!(interleaved.0[0]["id"], "selects|v1|a3");
    assert_eq!(interleaved.0[1]["id"], "selects|v2|a2");

    input.snapshot["columns"]
        .as_array_mut()
        .unwrap()
        .sort_by(|a, b| text(a, "objectId").cmp(text(b, "objectId")));
    assert_eq!(analyze_values(&input), interleaved);
}

#[test]
fn normalizes_and_truncates_source_lines_by_character() {
    let text = format!("  α\t β    {}   ", "é".repeat(240));
    let expected = format!("α β {}", "é".repeat(236));
    assert_eq!(snippet(&text), expected);
    let canonical = format!("   {} β   ", "é".repeat(240));
    assert_eq!(snippet(&canonical), "é".repeat(240));
}

#[test]
fn repeated_numbered_tables_rebind_through_catalog() {
    let input = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[
                {"id":"a","schema":"s","name":"tbl_9","kind":"table"},
                {"id":"b","schema":"s","name":"tbl_10","kind":"table"},
                {"id":"x","schema":"s","name":"view_x","kind":"view"},
                {"id":"y","schema":"s","name":"view_y","kind":"view"}
            ],
            "columns":[
                {"id":"a1","objectId":"a","name":"id","position":1},
                {"id":"b1","objectId":"b","name":"id","position":1},
                {"id":"x1","objectId":"x","name":"label","position":1},
                {"id":"y1","objectId":"y","name":"label","position":1}
            ],
            "relationships":[
                {"id":"selects|x|a1","source":"x","target":"a1","kind":"selects","provenance":"catalog"},
                {"id":"selects|y|b1","source":"y","target":"b1","kind":"selects","provenance":"catalog"}
            ],
            "definitions":[
                {"ownerId":"x","sql":"SELECT '🐘' = id AS label FROM s.tbl_9;"},
                {"ownerId":"y","sql":"SELECT '🐘' = id AS label FROM s.tbl_10;"}
            ]
        }),
    };
    let sql = |index: usize| {
        input.snapshot["definitions"][index]["sql"]
            .as_str()
            .unwrap()
    };
    let mut parser = ViewParser::default();
    assert_eq!(parser.parse(sql(0)).unwrap().1, None);
    assert_eq!(parser.parse(sql(1)).unwrap().1, Some("tbl_10"));
    let (rels, proofs) = analyze_values(&input);
    assert_eq!(rels[0]["id"], "selects|x1|a1");
    assert_eq!(rels[1]["id"], "selects|y1|b1");
    assert_eq!(proofs[0]["start"], 14);
    assert_eq!(proofs[1]["start"], 14);
    assert_eq!(proofs[1]["relationshipId"], "selects|y|b1");
    assert_eq!(proofs[1]["snippet"], sql(1));
}

#[test]
fn table_like_text_outside_final_table_token_is_not_reused() {
    let mut parser = ViewParser::default();
    for sql in [
        "SELECT id FROM s.tbl_1 -- tbl_1;",
        "SELECT id FROM s.tbl_1 -- tbl_2;",
        "SELECT id FROM s.tbl_1 t_1;",
        "SELECT id FROM s.tbl_1 t_2;",
        "SELECT id FROM s.\"tbl_1\";",
        "SELECT id FROM s.\"tbl_2\";",
        "SELECT id FROM s.tbl_1 CROSS JOIN s.tbl_3;",
        "SELECT id FROM s.tbl_1 CROSS JOIN s.tbl_4;",
    ] {
        assert_eq!(parser.parse(sql).unwrap().1, None);
    }
}

enum ColumnGroup<'a, V> {
    Contiguous(&'a [V]),
    Scattered(Vec<&'a V>),
}

impl<'a, V> ColumnGroup<'a, V> {
    fn len(&self) -> usize {
        match self {
            Self::Contiguous(columns) => columns.len(),
            Self::Scattered(columns) => columns.len(),
        }
    }

    fn at(&self, index: usize) -> &'a V {
        match self {
            Self::Contiguous(columns) => &columns[index],
            Self::Scattered(columns) => columns[index],
        }
    }

    fn iter(&self) -> impl Iterator<Item = &'a V> {
        let (contiguous, scattered): (&[V], &[&V]) = match self {
            Self::Contiguous(columns) => (columns, &[]),
            Self::Scattered(columns) => (&[], columns),
        };
        contiguous.iter().chain(scattered.iter().copied())
    }
}

struct Catalog<'a, V> {
    objects: HashMap<&'a str, &'a V>,
    relations: HashMap<(&'a str, &'a str), &'a str>,
    visible: HashMap<&'a str, &'a str>,
    columns: HashMap<&'a str, ColumnGroup<'a, V>>,
    named_columns: HashMap<&'a str, HashMap<&'a str, &'a V>>,
    dependencies: HashSet<(&'a str, &'a str)>,
    set_ops: HashSet<&'a str>,
}

impl<'a, V: JsonValue> Catalog<'a, V> {
    fn new(input: &'a CaptureData<V>) -> Option<Self> {
        let s = &input.snapshot;
        let mut c = Self {
            objects: HashMap::new(),
            relations: HashMap::new(),
            visible: HashMap::new(),
            columns: HashMap::new(),
            named_columns: HashMap::new(),
            dependencies: HashSet::new(),
            set_ops: HashSet::new(),
        };
        for obj in s["objects"].as_array()? {
            let id = text(obj, "id");
            c.objects.insert(id, obj);
            if matches!(text(obj, "kind"), "table" | "foreign" | "view" | "matview") {
                c.relations
                    .insert((text(obj, "schema"), text(obj, "name")), id);
            }
        }
        let mut columns = s["columns"].as_array()?;
        while let Some((first, rest)) = columns.split_first() {
            let owner = text(first, "objectId");
            let end = rest
                .iter()
                .position(|column| text(column, "objectId") != owner)
                .map_or(columns.len(), |index| index + 1);
            let (run, rest) = columns.split_at(end);
            match c.columns.entry(owner) {
                Entry::Vacant(entry) => {
                    entry.insert(ColumnGroup::Contiguous(run));
                }
                Entry::Occupied(mut entry) => {
                    // Capture sorts by owner, but other inputs can interleave them.
                    let group = entry.get_mut();
                    match group {
                        ColumnGroup::Contiguous(first) => {
                            *group = ColumnGroup::Scattered(first.iter().chain(run).collect());
                        }
                        ColumnGroup::Scattered(columns) => columns.extend(run),
                    }
                }
            }
            columns = rest;
        }
        for edge in s["relationships"].as_array()? {
            if text(edge, "kind") == "selects" && text(edge, "provenance") == "catalog" {
                c.dependencies
                    .insert((text(edge, "source"), text(edge, "target")));
            }
        }
        for (kind, row) in &input.metadata {
            match kind.as_str() {
                "visible_relation" => {
                    c.visible.insert(text(row, "name"), text(row, "id"));
                }
                "set_returning_operator" => {
                    c.set_ops.insert(row.as_str()?);
                }
                _ => {}
            }
        }
        Some(c)
    }
}

// Keep the admitted AST small. Any expression with additional binding or
// row-cardinality rules is analyzed by the compatibility worker.
fn references<'a>(
    expr: &'a Expr,
    set_ops: &HashSet<&str>,
    found: &mut impl FnMut(&'a [Ident]) -> Option<()>,
) -> Option<()> {
    use sqlparser::ast::BinaryOperator::*;
    match expr {
        Expr::Identifier(id) => found(std::slice::from_ref(id))?,
        Expr::CompoundIdentifier(ids) => found(ids)?,
        Expr::Value(_) => {}
        Expr::Nested(inner) | Expr::Cast { expr: inner, .. } => references(inner, set_ops, found)?,
        Expr::BinaryOp { left, op, right }
            if matches!(
                op,
                Plus | Minus
                    | Multiply
                    | Divide
                    | Modulo
                    | Eq
                    | NotEq
                    | Lt
                    | Gt
                    | LtEq
                    | GtEq
                    | And
                    | Or
            ) && (set_ops.is_empty() || !set_ops.contains(op.to_string().as_str())) =>
        {
            references(left, set_ops, found)?;
            references(right, set_ops, found)?;
        }
        _ => return None,
    }
    Some(())
}

struct Source<'a> {
    lines: Vec<Line<'a>>,
}

struct Line<'a> {
    sql: &'a str,
    offset: usize,
    chars: usize,
    supplementary: Vec<usize>,
    snippet: Option<Rc<str>>,
}

pub(super) fn snippet(line: &str) -> Cow<'_, str> {
    let line = line.trim();
    let mut space = false;
    for (index, (offset, ch)) in line.char_indices().enumerate() {
        if index == 240 {
            return Cow::Borrowed(&line[..offset]);
        }
        if ch.is_whitespace() {
            if ch != ' ' || space {
                let mut words = line.split_whitespace();
                let mut normalized = String::with_capacity(line.len().min(240));
                normalized.extend(
                    words
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .chain(words.flat_map(|word| std::iter::once(' ').chain(word.chars())))
                        .take(240),
                );
                return Cow::Owned(normalized);
            }
            space = true;
        } else {
            space = false;
        }
    }
    Cow::Borrowed(line)
}

impl<'a> Source<'a> {
    fn new(sql: &'a str) -> Self {
        let mut offset = 0;
        let lines = sql
            .split('\n')
            .map(|line| {
                let start = offset;
                // Parser columns count Unicode scalars. Only supplementary
                // characters add an extra UTF-16 unit to evidence offsets.
                let mut supplementary = Vec::new();
                let mut chars = line.len();
                if !line.is_ascii() {
                    chars = 0;
                    for ch in line.chars() {
                        if ch.len_utf16() == 2 {
                            supplementary.push(chars);
                        }
                        chars += 1;
                    }
                }
                offset += chars + supplementary.len() + 1;
                Line {
                    sql: line,
                    offset: start,
                    chars,
                    supplementary,
                    snippet: None,
                }
            })
            .collect();
        Self { lines }
    }
    fn position(&self, loc: Location) -> Option<usize> {
        let line = self
            .lines
            .get(usize::try_from(loc.line).ok()?.checked_sub(1)?)?;
        let col = usize::try_from(loc.column).ok()?.checked_sub(1)?;
        let col = col.min(line.chars);
        Some(line.offset + col + line.supplementary.partition_point(|&i| i < col))
    }

    fn snippet(&mut self, loc: Location, snippets: &mut HashSet<Rc<str>>) -> Option<Rc<str>> {
        let line = self
            .lines
            .get_mut(usize::try_from(loc.line).ok()?.checked_sub(1)?)?;
        Some(
            line.snippet
                .get_or_insert_with(|| {
                    let text = snippet(line.sql);
                    if let Some(shared) = snippets.get(text.as_ref()) {
                        return shared.clone();
                    }
                    let shared: Rc<str> = Rc::from(text.as_ref());
                    snippets.insert(shared.clone());
                    shared
                })
                .clone(),
        )
    }
}

struct Binding<'a> {
    relation: &'a str,
    schema: Option<&'a str>,
    name: &'a str,
}

fn bind<'a: 'b, 'b, V: JsonValue>(
    c: &mut Catalog<'a, V>,
    from: &'b TableFactor,
    table_name: Option<&str>,
) -> Option<Binding<'b>> {
    let TableFactor::Table {
        name,
        alias,
        args: None,
        sample: None,
        with_ordinality: false,
        ..
    } = from
    else {
        return None;
    };
    let rel = match name.0.as_slice() {
        [schema, table] => *c.relations.get(&(
            schema.as_ident()?.value.as_str(),
            table_name.unwrap_or(table.as_ident()?.value.as_str()),
        ))?,
        [table] => *c.visible.get(table.as_ident()?.value.as_str())?,
        _ => return None,
    };
    let table = c.objects.get(rel)?;
    let (schema, name) = match alias {
        Some(a) if a.columns.is_empty() => (None, a.name.value.as_str()),
        Some(_) => return None,
        None => (Some(text(*table, "schema")), text(*table, "name")),
    };
    let columns = c.columns.get(rel)?;
    c.named_columns.entry(rel).or_insert_with(|| {
        columns
            .iter()
            .map(|col| (text(col, "name"), &col["id"]))
            .collect()
    });
    Some(Binding {
        relation: rel,
        schema,
        name,
    })
}

struct View<'a, 'b, V> {
    catalog: &'b mut Catalog<'a, V>,
    owner: Rc<str>,
    source: Source<'b>,
    tables: Vec<Binding<'b>>,
    proofs: &'b mut ProjectedRows,
    snippets: &'b mut HashSet<Rc<str>>,
}

impl<'a, 'b, V: JsonValue> View<'a, 'b, V> {
    fn read(&mut self, expr: &Expr, mut origin: impl FnMut(&V, &str)) -> Option<()> {
        references(expr, &self.catalog.set_ops, &mut |ids| {
            let col = ids.last()?;
            let mut candidates = self
                .tables
                .iter()
                .filter(|t| match ids {
                    [_] => true,
                    [prefix, _] => prefix.value == t.name,
                    [schema, prefix, _] => {
                        t.schema == Some(schema.value.as_str()) && prefix.value == t.name
                    }
                    _ => false,
                })
                .filter_map(|t| self.catalog.named_columns[t.relation].get(col.value.as_str()));
            let target = *candidates.next()?;
            let target_id = target.as_str().unwrap_or_default();
            if candidates.next().is_some()
                || !self
                    .catalog
                    .dependencies
                    .contains(&(self.owner.as_ref(), target_id))
            {
                return None;
            }
            let first = ids.first()?.span.start;
            let start = self.source.position(first)?;
            let end = self.source.position(col.span.end)?;
            let snippet = self.source.snippet(first, self.snippets)?;
            let index = self.proofs.len();
            self.proofs.push([
                None,
                None,
                Some(Node::SharedString(self.owner.clone())),
                Some(Node::String(Cow::Borrowed("parsed"))),
                Some(Node::SharedString(snippet)),
                Some(Node::Number(start.into())),
                Some(Node::Number(end.into())),
            ]);
            self.proofs.write_id(
                0,
                2 + usize::MAX.ilog10() as usize,
                format_args!("e{index}"),
            );
            self.proofs.write_select_id(1, &self.owner, target_id);
            origin(target, target_id);
            Some(())
        })
    }
}

#[derive(Default)]
struct ViewParser<'a> {
    ast: Vec<Statement>,
    table_prefix: Option<(&'a str, usize)>,
}

fn numbered_table(sql: &str) -> Option<(&str, &str)> {
    let body = sql.strip_suffix(';')?;
    let prefix = body.trim_end_matches(|c: char| c.is_ascii_digit());
    (prefix.ends_with('_') && prefix != body).then_some((prefix, body))
}

fn numbered_table_prefix<'a>(sql: &'a str, ast: &[Statement]) -> Option<(&'a str, usize)> {
    let (prefix, body) = numbered_table(sql)?;
    let [Statement::Query(q)] = ast else {
        return None;
    };
    let SetExpr::Select(select) = q.body.as_ref() else {
        return None;
    };
    let [from] = select.from.as_slice() else {
        return None;
    };
    let TableFactor::Table {
        name, alias: None, ..
    } = &from.relation
    else {
        return None;
    };
    let [_, table] = name.0.as_slice() else {
        return None;
    };
    let table = table.as_ident()?;
    let line = body.rsplit('\n').next()?;
    let end = Location::new(
        body.split('\n').count() as u64,
        line.chars().count() as u64 + 1,
    );
    if !from.joins.is_empty() || table.quote_style.is_some() || table.span.end != end {
        return None;
    }
    let before_table = body.strip_suffix(&table.value)?;
    Some((prefix, before_table.len()))
}

impl<'a> ViewParser<'a> {
    fn parse(&mut self, sql: &'a str) -> Option<(&[Statement], Option<&'a str>)> {
        // The reused prefix includes every expression and its original span.
        // Only the final table identifier changes, and bind resolves it anew.
        if let Some((cached_prefix, start)) = self.table_prefix
            && let Some((prefix, body)) = numbered_table(sql)
            && prefix == cached_prefix
            && let Some(table) = body.get(start..)
            && table.len() <= 63
            && matches!(Token::make_word(table, None), Token::Word(word) if word.keyword == Keyword::NoKeyword)
        {
            return Some((&self.ast, Some(table)));
        }
        self.ast = Parser::parse_sql(&PostgreSqlDialect {}, sql).ok()?;
        self.table_prefix = numbered_table_prefix(sql, &self.ast);
        Some((&self.ast, None))
    }
}

fn view<'a, V: StringNode>(
    c: &mut Catalog<V>,
    owner: &str,
    sql: &'a str,
    edges: &mut ProjectedRows,
    proofs: &mut ProjectedRows,
    parser: &mut ViewParser<'a>,
    snippets: &mut HashSet<Rc<str>>,
) -> Option<()> {
    // PostgreSQL deparses views to one SELECT. Very large definitions use the
    // existing parser worker, which enforces a hard deadline.
    if sql.len() > 64 * 1024 {
        return None;
    }
    let (ast, table_name) = parser.parse(sql)?;
    let [Statement::Query(q)] = ast else {
        return None;
    };
    if q.with.is_some() || q.limit_clause.is_some() || q.fetch.is_some() || !q.locks.is_empty() {
        return None;
    }
    let SetExpr::Select(select) = q.body.as_ref() else {
        return None;
    };
    // DISTINCT ON can read expressions outside the projection.
    if matches!(select.distinct, Some(Distinct::On(_)))
        || select.having.is_some()
        || !select.named_window.is_empty()
        || !matches!(&select.group_by, GroupByExpr::Expressions(exprs,mods) if exprs.is_empty()&&mods.is_empty())
    {
        return None;
    }
    let order = if let Some(order) = &q.order_by {
        let [from] = select.from.as_slice() else {
            return None;
        };
        let OrderByKind::Expressions(expressions) = &order.kind else {
            return None;
        };
        let [sort] = expressions.as_slice() else {
            return None;
        };
        let Expr::Identifier(name) = &sort.expr else {
            return None;
        };
        if !from.joins.is_empty()
            || order.interpolate.is_some()
            || sort.with_fill.is_some()
            || matches!(sort.options.sort, Some(OrderBySort::Using(_)))
            || name.quote_style.is_some()
        {
            return None;
        }
        // PostgreSQL binds a bare sort name to an output before the input.
        let mut matches = 0;
        for item in &select.projection {
            let SelectItem::UnnamedExpr(Expr::Identifier(col)) = item else {
                return None;
            };
            if col.quote_style.is_some()
                || col.value.len() > 63
                || col.value.bytes().any(|b| b.is_ascii_uppercase())
            {
                return None;
            }
            matches += usize::from(col.value == name.value);
        }
        if matches != 1 {
            return None;
        }
        Some(&sort.expr)
    } else {
        None
    };
    let mut v = View {
        catalog: c,
        owner: Rc::from(owner),
        source: Source::new(sql),
        tables: Vec::new(),
        proofs,
        snippets,
    };
    for from in &select.from {
        // A JOIN condition sees only this join's operands. Comma-separated
        // sources with explicit joins use the compatibility resolver.
        if !v.tables.is_empty() && !from.joins.is_empty() {
            return None;
        }
        v.tables.push(bind(v.catalog, &from.relation, table_name)?);
        for join in &from.joins {
            v.tables.push(bind(v.catalog, &join.relation, None)?);
            match &join.join_operator {
                JoinOperator::Join(JoinConstraint::On(on))
                | JoinOperator::Inner(JoinConstraint::On(on)) => {
                    v.read(on, |_, _| {})?;
                }
                JoinOperator::CrossJoin(JoinConstraint::None) => {}
                _ => return None,
            }
        }
    }
    if v.catalog.columns.get(owner)?.len() != select.projection.len() {
        return None;
    }
    for (i, item) in select.projection.iter().enumerate() {
        let output = v.catalog.columns[owner].at(i);
        if output["position"].as_u64() != Some((i + 1) as u64) {
            return None;
        }
        let expr = match item {
            SelectItem::UnnamedExpr(e) | SelectItem::ExprWithAlias { expr: e, .. } => e,
            _ => return None,
        };
        let out = &output["id"];
        let first = edges.fields.len();
        v.read(expr, |target, target_id| {
            if !edges.fields[first..]
                .as_chunks::<{ Record::Relationship.fields().len() }>()
                .0
                .iter()
                .any(|edge| edge[2].as_ref().unwrap().as_str() == Some(target_id))
            {
                edges.push([
                    None,
                    Some(out.own_string()),
                    Some(target.own_string()),
                    Some(Node::String(Cow::Borrowed("selects"))),
                    Some(Node::String(Cow::Borrowed("parsed"))),
                    None,
                    None,
                ]);
                edges.write_select_id(0, out.as_str().unwrap_or_default(), target_id);
            }
        })?;
    }
    if let Some(predicate) = &select.selection {
        v.read(predicate, |_, _| {})?;
    }
    if let Some(sort) = order {
        v.read(sort, |_, _| {})?;
    }
    Some(())
}

pub(crate) struct ProjectedRows {
    record: Record,
    fields: Vec<Option<Node<'static>>>,
    ids: String,
    id_slots: Vec<(usize, u32, u32)>,
}

impl ProjectedRows {
    fn new(record: Record) -> Self {
        Self {
            record,
            fields: Vec::new(),
            ids: String::new(),
            id_slots: Vec::new(),
        }
    }

    fn len(&self) -> usize {
        self.fields.len() / self.record.fields().len()
    }

    fn push<const N: usize>(&mut self, fields: [Option<Node<'static>>; N]) {
        debug_assert_eq!(N, self.record.fields().len());
        self.fields.extend(fields);
    }

    fn write_select_id(&mut self, field: usize, source: &str, target: &str) {
        self.write_id(
            field,
            "selects||".len() + source.len() + target.len(),
            format_args!("selects|{source}|{target}"),
        );
    }

    fn write_id(&mut self, field: usize, max_bytes: usize, id: fmt::Arguments<'_>) {
        const SLAB_BYTES: usize = 64 * 1024;
        let slot = self.fields.len() - self.record.fields().len() + field;
        if max_bytes > SLAB_BYTES {
            self.fields[slot] = Some(Node::String(Cow::Owned(id.to_string())));
            return;
        }
        if self.ids.len() + max_bytes > SLAB_BYTES {
            self.freeze_ids();
        }
        let start = self.ids.len();
        fmt::write(&mut self.ids, id).unwrap();
        debug_assert!(self.ids.len() <= start + max_bytes);
        self.id_slots
            .push((slot, start as u32, self.ids.len() as u32));
    }

    fn freeze_ids(&mut self) {
        if self.id_slots.is_empty() {
            return;
        }
        let ids: Rc<str> = Rc::from(self.ids.as_str());
        for (slot, start, end) in self.id_slots.drain(..) {
            self.fields[slot] = Some(Node::CatalogString(ids.clone(), start, end));
        }
        self.ids.clear();
    }

    pub(crate) fn into_nodes(mut self) -> impl Iterator<Item = Node<'static>> {
        self.freeze_ids();
        shared_objects(self.record, self.fields)
    }

    pub(crate) fn into_values(mut self) -> impl Iterator<Item = Value> {
        self.freeze_ids();
        let width = self.record.fields().len();
        let count = self.len();
        let record = self.record;
        let mut fields = self.fields.into_iter();
        (0..count).map(move |_| Node::object_value(record, fields.by_ref().take(width)))
    }
}

pub(crate) type Records = (ProjectedRows, ProjectedRows);

pub(crate) fn analyze(input: &CaptureData<impl StringNode>) -> Option<Records> {
    let definitions = input.snapshot["definitions"].as_array()?;
    let mut edges = ProjectedRows::new(Record::Relationship);
    let mut proofs = ProjectedRows::new(Record::Evidence);
    if definitions.is_empty() {
        return Some((edges, proofs));
    }
    let mut catalog = Catalog::new(input)?;
    let mut parser = ViewParser::default();
    let mut snippets = HashSet::new();
    for def in definitions {
        let owner = text(def, "ownerId");
        let sql = text(def, "sql");
        match text(*catalog.objects.get(owner)?, "kind") {
            "view" | "matview" => view(
                &mut catalog,
                owner,
                sql,
                &mut edges,
                &mut proofs,
                &mut parser,
                &mut snippets,
            )?,
            "function" | "procedure" | "index" | "policy" | "trigger" => {}
            _ => return None,
        }
    }
    Some((edges, proofs))
}
