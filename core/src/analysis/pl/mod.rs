use super::{AnalysisResult, Parser, Value, json};
use crate::analysis::evidence::EvidenceSource;
use crate::analysis::{field, list};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

mod declarations;
#[cfg(test)]
#[path = "../../../bench/scoped.rs"]
mod scoped_bench;
mod sql;

#[test]
fn same_line_shadowed_declarations_remain_ambiguous() {
    let body = "DECLARE a bigint; BEGIN DECLARE a text; BEGIN PERFORM a; END; END";
    let cap = super::tests::fixture("plpgsql", body);
    assert!(super::analyze(&super::query::Catalog::new(&cap), &mut Parser::for_test()).is_none());
}

#[test]
fn repeated_record_initializers_keep_their_own_utf16_positions() {
    let init = "(SELECT ROW(actor) FROM s.events LIMIT 1)";
    let body = format!("DECLARE /* 𐐀 */ a record := {init}; b record := {init}; BEGIN NULL; END");
    let cap = super::tests::fixture("plpgsql", &body);
    let result =
        super::analyze(&super::query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
    let definition = field(&cap.metadata[0].1, "definition");
    assert_eq!(result.proofs.len(), 2);
    for (proof, (offset, _)) in result.proofs.iter().zip(definition.match_indices("actor")) {
        let start = definition[..offset].encode_utf16().count();
        assert_eq!(proof["start"], start);
        assert_eq!(proof["end"], start + "actor".len());
    }
}

#[test]
fn table_reads_wait_for_later_fragments_and_keep_fallbacks() {
    for (last, fallback) in [("actor", false), ("e.missing", true)] {
        let body = format!(
            "BEGIN PERFORM 1 FROM s.events; PERFORM actor FROM s.events; PERFORM {last} FROM s.events e; END"
        );
        let cap = super::tests::fixture("plpgsql", &body);
        let result =
            super::analyze(&super::query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
        assert_eq!(result.edges[0]["id"], "reads|f2|c2");
        if fallback {
            assert_eq!(result.edges[1]["id"], "reads|f2|r1");
            assert_eq!(result.edges[1]["provenance"], "fallback");
        } else {
            assert_eq!(result.edges.len(), 1);
            assert_eq!(result.proofs.len(), 2);
            assert_eq!(result.proofs[1]["id"], "e1");
        }
    }
}

#[test]
fn scoped_reads_preserve_column_evidence_and_suppress_table_fallback() {
    let body = "BEGIN WITH src AS (SELECT actor FROM s.events) INSERT INTO s.events(actor) SELECT actor FROM src; END";
    let cap = super::tests::fixture("plpgsql", body);
    let result =
        super::analyze(&super::query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
    assert_eq!(result.fallbacks, 0);
    let mut ids: Vec<_> = result.edges.iter().map(|edge| field(edge, "id")).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["inserts|f2|c2", "reads|f2|c2"]);
    assert!(
        result
            .proofs
            .iter()
            .any(|p| p["relationshipId"] == "reads|f2|c2")
    );
}

struct Expression<'a> {
    sql: &'a str,
    parser_input: Cow<'a, str>,
    delta: isize,
}

impl<'a> Expression<'a> {
    fn from_node(parser: &mut Parser, node: &'a Value) -> Option<Self> {
        let sql = node["query"].as_str()?;
        // PostgreSQL's RawParseMode distinguishes commands, expressions and assignments.
        match node["parseMode"].as_i64().unwrap_or(0) {
            0 | 1 => Some(Self {
                sql,
                parser_input: sql.into(),
                delta: 0,
            }),
            2 => Some(Self::select(sql, 0)),
            3..=5 => {
                let spans = parser.scan(sql)?;
                let [_, end] = *spans
                    .iter()
                    .find(|[a, b]| matches!(&sql[*a..*b], "=" | ":="))?;
                if sql[..end].contains('[') {
                    return None;
                }
                Some(Self::select(sql, end))
            }
            _ => None,
        }
    }

    fn select(sql: &'a str, start: usize) -> Self {
        const PREFIX: &str = "SELECT ";
        Self {
            sql,
            parser_input: format!("{PREFIX}{}", &sql[start..]).into(),
            delta: start as isize - PREFIX.len() as isize,
        }
    }
}

// Parser locations are byte offsets. Snapshot evidence uses UTF-16 offsets
// into the deparsed routine definition.
struct Source<'a> {
    evidence: EvidenceSource<'a>,
    delta: isize,
    tokens: Option<Vec<[usize; 2]>>,
}

impl<'a> Source<'a> {
    fn new(sql: &'a str, def: &str, delta: isize, position: Option<usize>) -> Self {
        let evidence = match position {
            Some(units) => EvidenceSource::at(sql, Some(units)),
            None => EvidenceSource::new(sql, def),
        };
        Self {
            evidence,
            delta,
            tokens: None,
        }
    }

    fn parse(&mut self, parser: &mut Parser, input: &str) -> Option<Value> {
        // Rewritten fragments need offsets in the original SQL.
        if self.tokens.is_some() || self.evidence.sql != input {
            return parser.sql(input);
        }
        let (tree, tokens) = parser.sql_scan(input)?;
        self.tokens = Some(tokens);
        Some(tree)
    }
}

struct RoutineBody<'a> {
    evidence: EvidenceSource<'a>,
    spans: &'a [[usize; 2]],
    commands: HashMap<(usize, &'static str), VecDeque<usize>>,
}

impl<'a> RoutineBody<'a> {
    fn new(body: &'a str, definition: &str, spans: &'a [[usize; 2]]) -> Self {
        let mut commands = HashMap::<_, VecDeque<_>>::new();
        let mut newlines = body.match_indices('\n').peekable();
        let mut line = 1;
        for (i, pair) in spans.windows(2).enumerate() {
            let [start, end] = pair[0];
            let word = &body[start..end];
            let command = if word.eq_ignore_ascii_case("perform") {
                "perform"
            } else if word.eq_ignore_ascii_case("call") {
                "call"
            } else if word.eq_ignore_ascii_case("return") {
                "return"
            } else {
                continue;
            };
            if !body[end..pair[1][0]]
                .bytes()
                .all(|b| b.is_ascii_whitespace())
            {
                continue;
            }
            while newlines.next_if(|(at, _)| *at < start).is_some() {
                line += 1;
            }
            commands
                .entry((line, command))
                .or_default()
                .push_back(i + 1);
        }
        Self {
            evidence: EvidenceSource::new(body, definition),
            spans,
            commands,
        }
    }

    fn command_source<'s>(
        &mut self,
        stmt: &Value,
        command: &'static str,
        tail: &'s str,
        prefix: usize,
    ) -> Option<Source<'s>> {
        let line = stmt["lineno"].as_u64()? as usize;
        let body = self.evidence.sql;
        let candidates = self.commands.get_mut(&(line, command))?;
        let index = candidates.iter().position(|&i| {
            let start = self.spans[i][0];
            body[start..].starts_with(tail)
                && self
                    .spans
                    .get(self.spans.partition_point(|[a, _]| *a < start + tail.len()))
                    .is_some_and(|[a, b]| &body[*a..*b] == ";")
        })?;
        let i = candidates.remove(index)?;
        let start = self.spans[i][0];
        let tokens = self.spans[i..]
            .iter()
            .take_while(|[a, _]| *a < start + tail.len())
            .map(|[a, b]| [a - start, b - start])
            .collect();
        let position = self.evidence.position(start)?;
        Some(Source {
            evidence: EvidenceSource::at(tail, Some(position)),
            delta: -(prefix as isize),
            tokens: Some(tokens),
        })
    }
}

#[test]
fn pl_commands_match_exact_tails_even_when_visited_out_of_order() {
    let body =
        "BEGIN\nPERFORM a(); CALL p(); PERFORM a() + 1; PERFORM a();\nPERFORM /* skip */ b(); END";
    let def = format!("-- 😀\n{body}");
    let spans = Parser::for_test().scan(body).unwrap();
    let mut source = RoutineBody::new(body, &def, &spans);
    let mut command_start = |line: usize, command, tail| {
        source
            .command_source(&json!({"lineno":line}), command, tail, 0)?
            .evidence
            .definition_start
    };
    let position = |byte: usize| Some(def[..byte].encode_utf16().count());
    assert_eq!(
        command_start(2, "perform", "a() + 1"),
        position(def.find("a() + 1").unwrap())
    );
    assert_eq!(
        command_start(2, "perform", "a()"),
        position(def.find("a()").unwrap())
    );
    assert_eq!(
        command_start(2, "perform", "a()"),
        position(def.rfind("a()").unwrap())
    );
    assert_eq!(
        command_start(2, "call", "p()"),
        position(def.find("p()").unwrap())
    );
    assert_eq!(command_start(2, "perform", "a()"), None);
    assert_eq!(command_start(3, "perform", "b()"), None);
}

struct State<'a, 'c> {
    catalog: &'a super::query::Catalog<'c>,
    routine: &'a Value,
    result: &'a mut AnalysisResult,
    variables: HashMap<String, Vec<String>>,
    trigger_tables: Vec<String>,
    table_reads: BTreeMap<&'c str, &'static str>,
    column_reads: HashSet<&'c str>,
    conflict: String,
    declarations: HashMap<usize, Vec<declarations::Declaration>>,
    datums: HashMap<(&'a str, u64), Option<(usize, &'a Value)>>,
    function: &'a Value,
    root: bool,
    trigger_vars: HashSet<String>,
    body: RoutineBody<'a>,
}

#[test]
fn trigger_tables_preserve_catalog_order_and_validate_only_matching_triggers() {
    let snapshot = json!({
        "objects":[{"id":"a","parentId":"x"},{"id":"b","parentId":"y"},{"id":"c","parentId":"x"}],
        "columns":[],
        "relationships":[
            {"kind":"executes","source":"a","target":"f"},
            {"kind":"executes","source":"b","target":"f"},
            {"kind":"executes","source":"c","target":"f"},
            {"kind":"executes","source":"missing","target":"g"}
        ]
    });
    let capture = super::Capture {
        snapshot,
        metadata: vec![],
        version: 160000,
    };
    let catalog = super::query::Catalog::new(&capture);
    assert_eq!(catalog.trigger_tables(&json!("f")).unwrap(), ["x", "y"]);
    assert!(catalog.trigger_tables(&json!("h")).unwrap().is_empty());
    assert!(catalog.trigger_tables(&json!("g")).is_none());
}

impl State<'_, '_> {
    fn edge(&mut self, kind: &str, target: &str, origin: &str) -> String {
        let owner = field(self.routine, "id");
        self.result.edge(self.catalog, owner, kind, target, origin)
    }

    fn modifies(&mut self, field: Option<&str>) -> Option<()> {
        for rel in self.trigger_tables.clone() {
            for col in self.catalog.relation_columns(&rel)? {
                if field.is_none_or(|name| col["name"] == name) {
                    self.edge("modifies", col["id"].as_str()?, "fallback");
                }
            }
        }
        Some(())
    }

    fn trigger_writes(&mut self) -> Option<()> {
        if self.trigger_tables.is_empty() {
            return Some(());
        }
        let f = self.function;
        let datums = f["datums"].as_array()?;
        // PostgreSQL 18 omits zero-valued fields in its sparse JSON.
        let new = f["new_varno"]
            .as_u64()
            .or_else(|| (datums.first()?["PLpgSQL_rec"]["refname"] == "new").then_some(0))?;
        let old = f["old_varno"].as_u64()?;
        fn targets(v: &Value, out: &mut Vec<u64>) {
            if let Some(list) = v.as_array() {
                for n in list {
                    targets(n, out);
                }
            }
            if let Some(obj) = v.as_object() {
                for (tag, n) in obj {
                    if matches!(
                        tag.as_str(),
                        "PLpgSQL_stmt_assign" | "PLpgSQL_stmt_foreach_a"
                    ) && let Some(id) = n["varno"].as_u64()
                    {
                        out.push(id);
                    }
                    for key in ["target", "var"] {
                        if let Some(id) = n[key]["PLpgSQL_rec"]["dno"].as_u64() {
                            out.push(id);
                        }
                        for field in list(&n[key]["PLpgSQL_row"]["fields"]) {
                            if let Some(id) = field["varno"].as_u64() {
                                out.push(id);
                            }
                        }
                    }
                    targets(n, out);
                }
            }
        }
        let mut writes = Vec::new();
        targets(&f["action"], &mut writes);
        for id in writes {
            if id == new {
                self.modifies(None)?;
            } else if let Some(field) = datums.get(id as usize)?.get("PLpgSQL_recfield") {
                let parent = field["recparentno"].as_u64().unwrap_or(0);
                if parent == new || parent == old {
                    self.modifies(Some(field["fieldname"].as_str()?))?;
                }
            }
        }
        Some(())
    }

    fn returned_copy(&mut self, parser: &mut Parser, mut initial: HashSet<u64>) -> Option<()> {
        if self.trigger_tables.is_empty() {
            return Some(());
        }
        let f = self.function;
        let datums = f["datums"].as_array()?;
        let mut copy = None;
        let mut fields = Vec::new();
        for stmt in list(&f["action"]["PLpgSQL_stmt_block"]["body"]) {
            if let Some(ret) = stmt.get("PLpgSQL_stmt_return") {
                if let Some(id) = copy {
                    let name = field(&datums[id as usize]["PLpgSQL_rec"], "refname");
                    if field(&ret["expr"]["PLpgSQL_expr"], "query")
                        .trim()
                        .eq_ignore_ascii_case(name)
                        // PG18 omits the expression for a direct variable return.
                        || (ret["expr"].is_null() && self.body.command_source(ret, "return", name, 0).is_some())
                    {
                        for field in fields {
                            self.modifies(Some(field))?;
                        }
                    }
                }
                break;
            }
            if let Some(assign) = stmt.get("PLpgSQL_stmt_assign") {
                let id = assign["varno"].as_u64().unwrap_or(0);
                let datum = datums.get(id as usize)?;
                if let Some(field) = datum.get("PLpgSQL_recfield")
                    && (copy == Some(field["recparentno"].as_u64().unwrap_or(0))
                        || initial.contains(&field["recparentno"].as_u64().unwrap_or(0)))
                {
                    copy = Some(field["recparentno"].as_u64().unwrap_or(0));
                    initial.clear();
                    fields.push(field["fieldname"].as_str()?);
                    continue;
                }
                copy = None;
                initial.clear();
                fields.clear();
                if datum["PLpgSQL_rec"]["lineno"]
                    .as_u64()
                    .is_some_and(|n| n > 0)
                {
                    let sql = field(&assign["expr"]["PLpgSQL_expr"], "query");
                    let toks = parser.scan(sql)?;
                    if let &[[a, b], [c, d], [e, f]] = toks.as_slice()
                        && declarations::identifier(&sql[a..b]).as_deref()
                            == datum["PLpgSQL_rec"]["refname"].as_str()
                        && matches!(&sql[c..d], ":=" | "=")
                        && (sql[e..f].eq_ignore_ascii_case("new")
                            || sql[e..f].eq_ignore_ascii_case("old"))
                    {
                        copy = Some(id);
                    }
                }
            } else {
                copy = None;
                initial.clear();
                fields.clear();
            }
        }
        Some(())
    }

    fn diagnostic(&mut self, identifier: &str, snippet: &str) {
        self.result
            .diagnostics
            .push(json!({"ownerId":self.routine["id"],"identifier":identifier,
            "reason":"missing","snippet":snippet.chars().take(240).collect::<String>()}));
    }

    fn fragment(
        &mut self,
        parser: &mut Parser,
        expression: Expression,
        dynamic: bool,
        source: Option<Source>,
    ) -> Option<()> {
        let Expression {
            sql,
            parser_input,
            delta,
        } = expression;
        let definition = field(self.routine, "definition");
        let mut source = source.unwrap_or_else(|| Source::new(sql, definition, delta, None));
        let Some(tree) = source.parse(parser, &parser_input) else {
            if !parser.sql_rejected(&parser_input)? {
                return None;
            }
            self.diagnostic(
                if dynamic {
                    "EXECUTE"
                } else {
                    "PL/pgSQL expression"
                },
                sql,
            );
            return Some(());
        };
        self.scoped_query(parser, source, &tree)?;
        if dynamic {
            let arg = &tree["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"];
            if let Some(command) = arg["A_Const"]["sval"]["sval"].as_str() {
                let mut src = Source::new(command, definition, 0, None);
                let Some(commands) = src.parse(parser, command) else {
                    if !parser.sql_rejected(command)? {
                        return None;
                    }
                    self.diagnostic("EXECUTE", sql);
                    return Some(());
                };
                if !sql.contains(command) {
                    src.evidence.definition_start = None;
                }
                let old = std::mem::take(&mut self.variables);
                let outcome = self.scoped_query(parser, src, &commands);
                self.variables = old;
                outcome?;
            } else {
                self.diagnostic("EXECUTE", sql);
            }
        }
        Some(())
    }

    fn scoped_query(&mut self, parser: &mut Parser, src: Source, tree: &Value) -> Option<()> {
        let tokens = match src.tokens {
            Some(tokens) => tokens,
            None => parser.scan(src.evidence.sql)?,
        };
        let mut fragment = super::query::pl_fragment(
            self.catalog,
            self.routine,
            tree,
            tokens,
            super::query::PlScope {
                variables: &self.variables,
                conflict: &self.conflict,
                delta: src.delta,
            },
            src.evidence,
        )?;
        // A later statement can narrow a table read to specific columns.
        fragment.edges.retain(|edge| {
            if edge["kind"] != "reads" {
                return true;
            }
            let target = field(edge, "target");
            if let Some(&table) = self.catalog.relations().by_id.get(target) {
                let id = field(table, "id");
                if edge["provenance"] == "fallback" {
                    self.table_reads.insert(id, "fallback");
                } else {
                    self.table_reads.entry(id).or_insert("parsed");
                }
                return false;
            }
            if let Some(parent) = self.catalog.column_parent(target) {
                self.column_reads.insert(parent);
            }
            true
        });
        self.result.append(fragment);
        Some(())
    }

    fn walk(&mut self, parser: &mut Parser, node: &Value, dynamic: bool) -> Option<()> {
        if let Some(items) = node.as_array() {
            for item in items {
                self.walk(parser, item, dynamic)?;
            }
        } else if let Some(map) = node.as_object() {
            for (tag, n) in map {
                match tag.as_str() {
                    "PLpgSQL_stmt_return"
                        if self.routine["returns"] == "trigger"
                            && matches!(
                                field(&n["expr"]["PLpgSQL_expr"], "query")
                                    .trim()
                                    .to_ascii_lowercase()
                                    .as_str(),
                                "new" | "old"
                            ) => {}
                    "PLpgSQL_expr" => {
                        let expr = Expression::from_node(parser, n)?;
                        self.fragment(parser, expr, dynamic, None)?;
                    }
                    "PLpgSQL_stmt_if" => {
                        for key in ["cond", "then_body", "elsif_list", "else_body"] {
                            self.walk(parser, &n[key], false)?;
                        }
                    }
                    "PLpgSQL_stmt_perform" => {
                        let expr = Expression::from_node(parser, &n["expr"]["PLpgSQL_expr"])?;
                        let tail = expr.sql.strip_prefix("SELECT")?.trim_start();
                        let source = self.body.command_source(
                            n,
                            "perform",
                            tail,
                            expr.sql.len() - tail.len(),
                        )?;
                        self.fragment(parser, expr, false, Some(source))?
                    }
                    "PLpgSQL_stmt_call" if n["is_call"] == true => {
                        self.procedure(parser, n)?;
                    }
                    "PLpgSQL_stmt_block" => {
                        self.block(parser, n)?;
                    }
                    "PLpgSQL_stmt_forc" | "PLpgSQL_stmt_fori" => {
                        for k in ["argquery", "lower", "upper", "step"] {
                            self.walk(parser, &n[k], false)?;
                        }
                        let var = n["var"].as_object()?.values().next()?["refname"].as_str()?;
                        let outer = self.variables.insert(var.into(), vec![]);
                        let trigger = self.trigger_vars.remove(var);
                        self.walk(parser, &n["body"], false)?;
                        self.variables.remove(var);
                        if let Some(prev) = outer {
                            self.variables.insert(var.into(), prev);
                        }
                        if trigger {
                            self.trigger_vars.insert(var.into());
                        }
                    }
                    "PLpgSQL_stmt_dynexecute" | "PLpgSQL_stmt_dynfors" => {
                        for (k, v) in n.as_object()? {
                            self.walk(parser, v, k == "query")?;
                        }
                    }
                    "PLpgSQL_stmt_execsql"
                    | "PLpgSQL_stmt_return"
                    | "PLpgSQL_stmt_assign"
                    | "PLpgSQL_stmt_fors"
                    | "PLpgSQL_stmt_return_query"
                    | "PLpgSQL_stmt_raise"
                    | "PLpgSQL_stmt_while"
                    | "PLpgSQL_stmt_loop"
                    | "PLpgSQL_if_elsif" => self.walk(parser, n, false)?,
                    _ if tag.starts_with("PLpgSQL_stmt_") => return None,
                    _ => self.walk(parser, n, tag == "dynquery")?,
                }
            }
        }
        Some(())
    }

    fn block(&mut self, parser: &mut Parser, block: &Value) -> Option<()> {
        let outer = self.variables.clone();
        let triggers = self.trigger_vars.clone();
        let decls = self
            .declarations
            .remove(&(block["lineno"].as_u64().unwrap_or(0) as usize))
            .unwrap_or_default();
        let root = std::mem::take(&mut self.root);
        let mut copies = HashSet::new();
        let body = self.body.evidence.sql;
        let definition = field(self.routine, "definition");
        for decl in decls {
            let rows = if let Some(var) = &decl.alias_for {
                self.variables.get(var)?.clone()
            } else {
                let (datum_index, value) = self
                    .datums
                    .get(&(decl.name.as_str(), decl.line as u64))
                    .copied()??;
                if !value["default_val"].is_null() {
                    self.walk(parser, &value["default_val"], false)?;
                } else if decl.type_schema.is_none()
                    && decl.type_name == "record"
                    && let Some(range) = decl.initializer.clone()
                {
                    let sql = &body[range.clone()];
                    let expr = Expression::select(sql, 0);
                    let position = self.body.evidence.position(range.start);
                    let source = Source::new(sql, definition, expr.delta, position);
                    self.fragment(parser, expr, false, Some(source))?;
                    if self.trigger_vars.contains(&sql.trim().to_ascii_lowercase()) {
                        copies.insert(datum_index as u64);
                    }
                }
                if !value["cursor_explicit_expr"].is_null() {
                    let vars = self.variables.clone();
                    if let Some(idx) = value["cursor_explicit_argrow"].as_u64() {
                        for f in
                            list(&self.function["datums"][idx as usize]["PLpgSQL_row"]["fields"])
                        {
                            self.variables.insert(f["name"].as_str()?.into(), vec![]);
                        }
                    }
                    self.walk(parser, &value["cursor_explicit_expr"], false)?;
                    self.variables = vars;
                }
                decl.relation_id(self.catalog, self.routine)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            };
            if let Some(label) = decl.label {
                self.variables
                    .insert(format!("{label}\0{}", decl.name), rows.clone());
            }
            self.trigger_vars.remove(&decl.name);
            self.variables.insert(decl.name, rows);
        }
        if root {
            self.returned_copy(parser, copies)?;
        }
        self.walk(parser, &block["body"], false)?;
        if !block["exceptions"].is_null() {
            for name in ["sqlstate", "sqlerrm"] {
                self.variables.insert(name.into(), vec![]);
            }
            self.walk(parser, &block["exceptions"], false)?;
        }
        self.variables = outer;
        self.trigger_vars = triggers;
        Some(())
    }
}

pub(super) fn analyze(
    catalog: &super::query::Catalog,
    parser: &mut Parser,
    routine: &Value,
    result: &mut AnalysisResult,
) -> Option<()> {
    let body = field(routine, "body");
    let spans = parser.scan(body);
    let decls = match spans
        .as_deref()
        .and_then(|spans| declarations::scan(body, spans))
    {
        Some(decls) => decls,
        None => match parser.pl(field(routine, "definition"))? {
            Err(error) if !error.ends_with("is not a known variable") => {
                return super::fallback::analyze(catalog, routine, result);
            }
            _ => return None,
        },
    };
    let tree = match declarations::parse(catalog, routine, parser, &decls)? {
        Ok(tree) => tree,
        Err(()) => return super::fallback::analyze(catalog, routine, result),
    };
    let function = &tree.as_array()?.first()?["PLpgSQL_function"];
    let tables = catalog.trigger_tables(&routine["id"])?;
    let mut state = State {
        catalog,
        routine,
        result,
        variables: HashMap::new(),
        trigger_tables: tables,
        table_reads: BTreeMap::new(),
        column_reads: HashSet::new(),
        conflict: match field(routine, "variableConflict")
            .to_ascii_lowercase()
            .as_str()
        {
            "use_column" => "use_column",
            "use_variable" => "use_variable",
            _ => "error",
        }
        .into(),
        declarations: HashMap::new(),
        datums: HashMap::with_capacity(decls.len()),
        trigger_vars: HashSet::new(),
        body: RoutineBody::new(body, field(routine, "definition"), spans.as_deref()?),
        root: true,
        function,
    };
    for line in body
        .lines()
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with('#'))
    {
        if let Some(mode) = line.strip_prefix("#variable_conflict").map(str::trim) {
            state.conflict = mode.to_ascii_lowercase();
        }
    }
    let datums = list(&function["datums"]);
    for (i, datum) in datums.iter().enumerate() {
        let Some(value) = datum
            .get("PLpgSQL_rec")
            .or_else(|| datum.get("PLpgSQL_var"))
        else {
            continue;
        };
        let Some(name) = value["refname"].as_str() else {
            continue;
        };
        if value["lineno"].is_null() {
            if state.variables.insert(name.into(), vec![]).is_some() {
                return None;
            }
        } else if !decls.is_empty()
            && let Some(line) = value["lineno"].as_u64()
        {
            // Same-line duplicates are ambiguous only if the block references them.
            state
                .datums
                .entry((name, line))
                .and_modify(|entry| *entry = None)
                .or_insert(Some((i, value)));
        }
    }
    for (i, rel) in list(&routine["argRelations"]).iter().enumerate() {
        let rows = rel
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();
        state.variables.insert(format!("${}", i + 1), rows.clone());
        if let Some(name) = routine["argNames"][i].as_str() {
            state.variables.insert(name.into(), rows);
        }
    }
    for name in ["new", "old"] {
        if !state.trigger_tables.is_empty() {
            state
                .variables
                .insert(name.into(), state.trigger_tables.clone());
            state.trigger_vars.insert(name.into());
        }
    }
    for decl in decls {
        state
            .declarations
            .entry(decl.block_line)
            .or_default()
            .push(decl);
    }
    state.trigger_writes()?;
    state.walk(parser, &function["action"], false)?;
    if !state.declarations.is_empty() {
        return None;
    }
    for (table, origin) in std::mem::take(&mut state.table_reads) {
        if origin == "fallback" || !state.column_reads.contains(table) {
            state.edge("reads", table, origin);
        }
    }
    Some(())
}
