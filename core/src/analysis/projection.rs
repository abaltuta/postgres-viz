use super::*;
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

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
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
    let rel = rels.into_iter().next().unwrap();
    let proof = proofs.into_iter().next().unwrap();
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
    let (edges, proofs) = analyze(&input).unwrap();
    let expected = native(
        &input,
        ViewAnalysis::NeedsResolver,
        std::path::Path::new(""),
    )
    .unwrap();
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
    let (edges, proofs) = analyze(&input).unwrap();
    let expected = native(
        &input,
        ViewAnalysis::NeedsResolver,
        std::path::Path::new(""),
    )
    .unwrap();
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
fn projection_generates_canonical_ids() {
    let snapshot = json!({
        "objects": [{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
        "columns": [{"id":"cα","name":"x","objectId":"r1","position":1},{"id":"cβ","name":"y","objectId":"r2","position":1}],
        "relationships": [{"id":"custom-id","source":"r2","target":"cα","kind":"selects","provenance":"catalog"}],
        "definitions": [{"ownerId":"r2","sql":"SELECT x + x AS y FROM s.tbl;"}]
    });
    let input = Capture {
        snapshot,
        deferred: Default::default(),
        version: 160000,
        metadata: Vec::new(),
    };
    let (edges, proofs) = analyze(&input).unwrap();
    assert_eq!(edges.len(), 1);
    let edge = &edges[0];
    assert_eq!(edge["source"], "cβ");
    assert_eq!(edge["target"], "cα");
    assert_eq!(edge["id"].as_str(), Some("selects|cβ|cα"));
    assert_eq!(proofs.len(), 2);
    for (proof, id) in proofs.iter().zip(["e0", "e1"]) {
        assert_eq!(proof["id"].as_str(), Some(id));
        assert_eq!(proof["relationshipId"].as_str(), Some("selects|r2|cα"));
    }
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
    let (rels, proofs) = analyze(&input).unwrap();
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
    let interleaved = analyze(&input).unwrap();
    assert_eq!(interleaved.0[0]["id"], "selects|v1|a3");
    assert_eq!(interleaved.0[1]["id"], "selects|v2|a2");

    input.snapshot["columns"]
        .as_array_mut()
        .unwrap()
        .sort_by(|a, b| text(a, "objectId").cmp(text(b, "objectId")));
    assert_eq!(analyze(&input).unwrap(), interleaved);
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
    let (rels, proofs) = analyze(&input).unwrap();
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

enum ColumnGroup<'a> {
    Contiguous(&'a [Value]),
    Scattered(Vec<&'a Value>),
}

impl<'a> ColumnGroup<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Contiguous(columns) => columns.len(),
            Self::Scattered(columns) => columns.len(),
        }
    }

    fn at(&self, index: usize) -> &'a Value {
        match self {
            Self::Contiguous(columns) => &columns[index],
            Self::Scattered(columns) => columns[index],
        }
    }

    fn iter(&self) -> impl Iterator<Item = &'a Value> {
        let (contiguous, scattered): (&[Value], &[&Value]) = match self {
            Self::Contiguous(columns) => (columns, &[]),
            Self::Scattered(columns) => (&[], columns),
        };
        contiguous.iter().chain(scattered.iter().copied())
    }
}

struct Catalog<'a> {
    objects: HashMap<&'a str, &'a Value>,
    relations: HashMap<(&'a str, &'a str), &'a str>,
    visible: HashMap<&'a str, &'a str>,
    columns: HashMap<&'a str, ColumnGroup<'a>>,
    named_columns: HashMap<&'a str, HashMap<&'a str, &'a Value>>,
    dependencies: HashSet<(&'a str, &'a str)>,
    set_ops: HashSet<&'a str>,
}

impl<'a> Catalog<'a> {
    fn new(input: &'a Capture) -> Option<Self> {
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
        let mut columns = s["columns"].as_array()?.as_slice();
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
    snippet: Option<String>,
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

    fn snippet(&mut self, loc: Location) -> Option<&str> {
        let line = self
            .lines
            .get_mut(usize::try_from(loc.line).ok()?.checked_sub(1)?)?;
        Some(
            line.snippet
                .get_or_insert_with(|| snippet(line.sql).into_owned()),
        )
    }
}

struct Binding<'a> {
    relation: &'a str,
    schema: Option<&'a str>,
    name: &'a str,
}

fn bind<'a: 'b, 'b>(
    c: &mut Catalog<'a>,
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
        None => (Some(text(table, "schema")), text(table, "name")),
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

struct View<'a, 'b> {
    catalog: &'b mut Catalog<'a>,
    owner: &'b str,
    source: Source<'b>,
    tables: Vec<Binding<'b>>,
    proofs: &'b mut Vec<Value>,
}

impl<'a, 'b> View<'a, 'b> {
    fn read(&mut self, expr: &Expr, mut origin: impl FnMut(&str)) -> Option<()> {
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
                || !self.catalog.dependencies.contains(&(self.owner, target_id))
            {
                return None;
            }
            let first = ids.first()?.span.start;
            let start = self.source.position(first)?;
            let end = self.source.position(col.span.end)?;
            let snippet = self.source.snippet(first)?;
            let index = self.proofs.len();
            self.proofs.push(json!({
                "id":format!("e{index}"), "relationshipId":format!("selects|{}|{target_id}",self.owner),
                "ownerId":self.owner, "provenance":"parsed", "snippet":snippet, "start":start, "end":end
            }));
            origin(target_id);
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

fn view<'a>(
    c: &mut Catalog<'_>,
    owner: &str,
    sql: &'a str,
    edges: &mut Vec<Value>,
    proofs: &mut Vec<Value>,
    parser: &mut ViewParser<'a>,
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
        owner,
        source: Source::new(sql),
        tables: Vec::new(),
        proofs,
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
                    v.read(on, |_| {})?;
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
        let out = text(output, "id");
        let first = edges.len();
        v.read(expr, |target| {
            if !edges[first..].iter().any(|edge| edge["target"] == target) {
                edges.push(json!({"id":format!("selects|{out}|{target}"), "source":out,
                    "target":target, "kind":"selects", "provenance":"parsed"}));
            }
        })?;
    }
    if let Some(predicate) = &select.selection {
        v.read(predicate, |_| {})?;
    }
    if let Some(sort) = order {
        v.read(sort, |_| {})?;
    }
    Some(())
}

pub(crate) type Records = (Vec<Value>, Vec<Value>);

pub(crate) fn analyze(input: &Capture) -> Option<Records> {
    let definitions = input.snapshot["definitions"].as_array()?;
    let mut edges = Vec::new();
    let mut proofs = Vec::new();
    if definitions.is_empty() {
        return Some((edges, proofs));
    }
    let mut catalog = Catalog::new(input)?;
    let mut parser = ViewParser::default();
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
            )?,
            "function" | "procedure" | "index" | "policy" | "trigger" => {}
            _ => return None,
        }
    }
    Some((edges, proofs))
}
