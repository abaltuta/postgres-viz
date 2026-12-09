use super::*;
use sqlparser::ast::{
    Expr, GroupByExpr, Ident, JoinConstraint, JoinOperator, SelectItem, SetExpr, Statement,
    TableFactor,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Location;
use std::borrow::Cow;
use std::fmt::Write;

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
    assert_eq!(rels[0]["id"], "selects|c2|c1");
    assert_eq!(proofs[0]["start"], 8);
    assert_eq!(proofs[0]["end"], 9);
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
fn normalizes_and_truncates_source_lines_by_character() {
    let text = format!("  α\t β    {}   ", "é".repeat(240));
    let expected = format!("α β {}", "é".repeat(236));
    assert_eq!(snippet(&text), expected);
    let canonical = format!("   {} β   ", "é".repeat(240));
    assert_eq!(snippet(&canonical), "é".repeat(240));
}

struct Catalog<'a> {
    objects: HashMap<&'a str, &'a Value>,
    relations: HashMap<(&'a str, &'a str), &'a str>,
    visible: HashMap<&'a str, &'a str>,
    columns: HashMap<&'a str, Vec<&'a Value>>,
    named_columns: HashMap<&'a str, HashMap<&'a str, &'a str>>,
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
        for col in s["columns"].as_array()? {
            c.columns
                .entry(text(col, "objectId"))
                .or_default()
                .push(col);
        }
        for edge in s["relationships"].as_array()? {
            if edge["kind"] == "selects" && edge["provenance"] == "catalog" {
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
    snippet: Option<Cow<'a, str>>,
}

fn snippet(line: &str) -> Cow<'_, str> {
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
                offset += line.encode_utf16().count() + 1;
                Line {
                    sql: line,
                    offset: start,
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
        Some(
            line.offset
                + line
                    .sql
                    .chars()
                    .take(col)
                    .map(char::len_utf16)
                    .sum::<usize>(),
        )
    }

    fn snippet(&mut self, loc: Location) -> Option<&str> {
        let line = self
            .lines
            .get_mut(usize::try_from(loc.line).ok()?.checked_sub(1)?)?;
        Some(line.snippet.get_or_insert_with(|| snippet(line.sql)))
    }
}

struct Binding<'a> {
    relation: &'a str,
    schema: Option<&'a str>,
    name: &'a str,
}

fn bind<'a: 'b, 'b>(c: &mut Catalog<'a>, from: &'b TableFactor) -> Option<Binding<'b>> {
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
            table.as_ident()?.value.as_str(),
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
            .map(|col| (text(col, "name"), text(col, "id")))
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
            if candidates.next().is_some()
                || !self.catalog.dependencies.contains(&(self.owner, target))
            {
                return None;
            }
            let first = ids.first()?.span.start;
            let start = self.source.position(first)?;
            let end = self.source.position(col.span.end)?;
            let snippet = self.source.snippet(first)?;
            let index = self.proofs.len();
            let mut proof_id =
                String::with_capacity(2 + index.checked_ilog10().unwrap_or(0) as usize);
            write!(&mut proof_id, "e{index}").unwrap();
            self.proofs.push(record([
                ("id", proof_id.into()),
                ("ownerId", self.owner.into()),
                ("relationshipId", select_id(self.owner, target).into()),
                ("provenance", "parsed".into()),
                ("snippet", snippet.into()),
                ("start", start.into()),
                ("end", end.into()),
            ]));
            origin(target);
            Some(())
        })
    }
}

fn record<const N: usize>(fields: [(&str, Value); N]) -> Value {
    let mut row = serde_json::Map::new();
    for (key, value) in fields {
        row.insert(key.to_owned(), value);
    }
    Value::Object(row)
}

fn select_id(source: &str, target: &str) -> String {
    let mut id = String::with_capacity("selects||".len() + source.len() + target.len());
    id.push_str("selects|");
    id.push_str(source);
    id.push('|');
    id.push_str(target);
    id
}

fn view(
    c: &mut Catalog,
    owner: &str,
    sql: &str,
    edges: &mut Vec<Value>,
    proofs: &mut Vec<Value>,
) -> Option<()> {
    // PostgreSQL deparses views to one SELECT. Very large definitions use the
    // existing parser worker, which enforces a hard deadline.
    if sql.len() > 64 * 1024 {
        return None;
    }
    let ast = Parser::parse_sql(&PostgreSqlDialect {}, sql).ok()?;
    let [Statement::Query(q)] = ast.as_slice() else {
        return None;
    };
    if q.with.is_some()
        || q.order_by.is_some()
        || q.limit_clause.is_some()
        || q.fetch.is_some()
        || !q.locks.is_empty()
    {
        return None;
    }
    let SetExpr::Select(select) = q.body.as_ref() else {
        return None;
    };
    if select.distinct.is_some()
        || select.having.is_some()
        || !select.named_window.is_empty()
        || !matches!(&select.group_by, GroupByExpr::Expressions(exprs,mods) if exprs.is_empty()&&mods.is_empty())
    {
        return None;
    }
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
        v.tables.push(bind(v.catalog, &from.relation)?);
        for join in &from.joins {
            v.tables.push(bind(v.catalog, &join.relation)?);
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
        let output = v.catalog.columns[owner][i];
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
            if !edges[first..].iter().any(|e| text(e, "target") == target) {
                edges.push(record([
                    ("id", select_id(out, target).into()),
                    ("kind", "selects".into()),
                    ("source", out.into()),
                    ("target", target.into()),
                    ("provenance", "parsed".into()),
                ]));
            }
        })?;
    }
    if let Some(predicate) = &select.selection {
        v.read(predicate, |_| {})?;
    }
    Some(())
}

pub(super) fn analyze(input: &Capture) -> Option<(Vec<Value>, Vec<Value>)> {
    let definitions = input.snapshot["definitions"].as_array()?;
    let (mut edges, mut proofs) = (Vec::new(), Vec::new());
    if definitions.is_empty() {
        return Some((edges, proofs));
    }
    let mut catalog = Catalog::new(input)?;
    for def in definitions {
        let owner = text(def, "ownerId");
        let sql = text(def, "sql");
        match text(catalog.objects.get(owner)?, "kind") {
            "view" | "matview" => view(&mut catalog, owner, sql, &mut edges, &mut proofs)?,
            "function" | "procedure" | "index" | "policy" | "trigger" => {}
            _ => return None,
        }
    }
    Some((edges, proofs))
}
