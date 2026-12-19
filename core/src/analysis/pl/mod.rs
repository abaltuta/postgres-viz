use super::{Capture, Changes, Parser, Value, json};
use crate::analysis::evidence::{EvidenceSource, unique_offset};
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

mod declarations;
#[cfg(test)]
#[path = "../../../bench/scoped.rs"]
mod scoped_bench;
mod sql;

#[test]
fn same_line_shadowed_declarations_remain_ambiguous() {
    let body = "DECLARE a bigint; BEGIN DECLARE a text; BEGIN PERFORM a; END; END";
    let cap = super::tests::fixture("plpgsql", body);
    assert!(super::analyze(&super::query::Catalog::new(&cap), &mut Parser::new()).is_none());
}

#[test]
fn scoped_reads_preserve_column_evidence_and_suppress_table_fallback() {
    let body = "BEGIN WITH src AS (SELECT actor FROM s.events) INSERT INTO s.events(actor) SELECT actor FROM src; END";
    let cap = super::tests::fixture("plpgsql", body);
    let changes = super::analyze(&super::query::Catalog::new(&cap), &mut Parser::new()).unwrap();
    assert_eq!(changes.fallbacks, 0);
    let mut ids: Vec<_> = changes.edges.iter().map(|edge| text(edge, "id")).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["inserts|f2|c2", "reads|f2|c2"]);
    assert!(
        changes
            .proofs
            .iter()
            .any(|p| p["relationshipId"] == "reads|f2|c2")
    );
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

// All locations from libpg_query are byte offsets. Evidence in snapshot v1
// uses UTF-16 offsets into the deparsed CREATE FUNCTION statement.
struct Source<'a> {
    evidence: EvidenceSource<'a>,
    delta: isize,
    lexemes: OnceCell<Option<Vec<super::Lexeme>>>,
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
            lexemes: OnceCell::new(),
        }
    }

    fn identifier(&self, location: usize, parts: &[&str]) -> Option<(usize, usize)> {
        let pos = location.checked_add_signed(self.delta)?;
        let tokens = self
            .lexemes
            .get_or_init(|| super::tokens(self.evidence.sql))
            .as_ref()?;
        let i = tokens.binary_search_by_key(&pos, |t| t.range.start).ok()?;
        let mut tokens = tokens[i..].iter();
        let mut end = 0;
        for (i, part) in parts.iter().enumerate() {
            if i != 0 && tokens.next()?.token != sqlparser::tokenizer::Token::Period {
                return None;
            }
            let token = tokens.next()?;
            match &token.token {
                sqlparser::tokenizer::Token::Word(w)
                    if w.value == *part
                        || w.quote_style.is_none() && w.value.eq_ignore_ascii_case(part) => {}
                sqlparser::tokenizer::Token::Placeholder(p) if p == part => {}
                sqlparser::tokenizer::Token::Mul if *part == "*" => {}
                _ => return None,
            }
            end = token.range.end;
        }
        Some((pos, end))
    }

    fn snippet(&self, location: usize) -> Option<&str> {
        let pos = location.checked_add_signed(self.delta)?;
        self.evidence
            .sql
            .is_char_boundary(pos)
            .then(|| self.evidence.snippet(pos))
    }
}

struct Commands<'a> {
    body: EvidenceSource<'a>,
    spans: &'a [[usize; 2]],
    by_line: HashMap<(usize, &'static str), VecDeque<usize>>,
}

impl<'a> Commands<'a> {
    fn new(body: &'a str, def: &str, spans: &'a [[usize; 2]]) -> Self {
        let mut by_line = HashMap::<_, VecDeque<_>>::new();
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
            by_line.entry((line, command)).or_default().push_back(i + 1);
        }
        Self {
            body: EvidenceSource::new(body, def),
            spans,
            by_line,
        }
    }

    fn position(&mut self, line: usize, command: &'static str, tail: &str) -> Option<usize> {
        let body = self.body.sql;
        let candidates = self.by_line.get_mut(&(line, command))?;
        let index = candidates.iter().position(|&i| {
            let start = self.spans[i][0];
            body[start..].starts_with(tail)
                && self
                    .spans
                    .get(self.spans.partition_point(|[a, _]| *a < start + tail.len()))
                    .is_some_and(|[a, b]| &body[*a..*b] == ";")
        })?;
        self.body.position(self.spans[candidates.remove(index)?][0])
    }
}

#[test]
fn pl_commands_match_exact_tails_even_when_visited_out_of_order() {
    let body =
        "BEGIN\nPERFORM a(); CALL p(); PERFORM a() + 1; PERFORM a();\nPERFORM /* skip */ b(); END";
    let def = format!("-- 😀\n{body}");
    let spans = Parser::new().scan(body).unwrap();
    let mut commands = Commands::new(body, &def, &spans);
    let position = |byte: usize| Some(def[..byte].encode_utf16().count());
    assert_eq!(
        commands.position(2, "perform", "a() + 1"),
        position(def.find("a() + 1").unwrap())
    );
    assert_eq!(
        commands.position(2, "perform", "a()"),
        position(def.find("a()").unwrap())
    );
    assert_eq!(
        commands.position(2, "perform", "a()"),
        position(def.rfind("a()").unwrap())
    );
    assert_eq!(
        commands.position(2, "call", "p()"),
        position(def.find("p()").unwrap())
    );
    assert_eq!(commands.position(2, "perform", "a()"), None);
    assert_eq!(commands.position(3, "perform", "b()"), None);
}

#[derive(Default)]
pub(super) struct Batch<'c> {
    row_types: OnceCell<declarations::RowTypes<'c>>,
    indexes: Option<Indexes<'c>>,
    added: HashSet<String>,
    indexed_edges: usize,
}

struct Indexes<'c> {
    objects: HashMap<&'c str, &'c Value>,
    relations: HashMap<&'c str, Vec<&'c Value>>,
    columns: HashMap<&'c str, Vec<&'c Value>>,
    triggers: HashMap<&'c str, Vec<&'c Value>>,
}

impl<'c> Indexes<'c> {
    fn new(snapshot: &'c Value) -> Option<Self> {
        let mut objects = HashMap::new();
        for object in array(&snapshot["objects"]) {
            objects.insert(object["id"].as_str()?, object);
        }
        let mut relations = HashMap::<_, Vec<_>>::new();
        for &object in objects.values() {
            if matches!(
                text(object, "kind"),
                "table" | "foreign" | "matview" | "view"
            ) && let Some(name) = object["name"].as_str()
            {
                relations.entry(name).or_default().push(object);
            }
        }
        let mut columns = HashMap::<_, Vec<_>>::new();
        for column in array(&snapshot["columns"]) {
            columns
                .entry(column["objectId"].as_str()?)
                .or_default()
                .push(column);
        }
        let mut triggers = HashMap::<_, Vec<_>>::new();
        for edge in array(&snapshot["relationships"]) {
            if edge["kind"] == "executes"
                && let Some(target) = edge["target"].as_str()
            {
                triggers.entry(target).or_default().push(edge);
            }
        }
        Some(Self {
            objects,
            relations,
            columns,
            triggers,
        })
    }

    fn trigger_tables(&self, owner: &Value) -> Option<Vec<String>> {
        let mut tables = Vec::new();
        for edge in self.triggers.get(owner.as_str()?).into_iter().flatten() {
            let parent = self.objects.get(edge["source"].as_str()?)?["parentId"].as_str()?;
            if !tables.iter().any(|table| table == parent) {
                tables.push(parent.to_owned());
            }
        }
        Some(tables)
    }
}

struct State<'a, 'c> {
    capture: &'a Capture,
    row_types: &'a declarations::RowTypes<'c>,
    catalog: &'a super::query::Catalog<'c>,
    routine: &'a Value,
    changes: &'a mut Changes,
    variables: HashMap<String, Vec<String>>,
    indexes: &'a Indexes<'c>,
    trigger_tables: Vec<String>,
    known: &'a HashSet<String>,
    added: &'a mut HashSet<String>,
    whole: BTreeSet<(String, String)>,
    precise: HashSet<(String, String)>,
    uncertain: HashSet<String>,
    conflict: String,
    declarations: HashMap<usize, Vec<declarations::Declaration>>,
    datums: HashMap<(&'a str, u64), Option<(usize, &'a Value)>>,
    function: &'a Value,
    root: bool,
    trigger_vars: HashSet<String>,
    body_spans: &'a [[usize; 2]],
    commands: Option<Commands<'a>>,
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
    let indexes = Indexes::new(&snapshot).unwrap();
    assert_eq!(indexes.trigger_tables(&json!("f")).unwrap(), ["x", "y"]);
    assert_eq!(indexes.trigger_tables(&json!("h")).unwrap().len(), 0);
    assert!(indexes.trigger_tables(&json!("g")).is_none());
}

#[test]
fn repeated_pl_references_share_their_normalized_source_line() {
    let sql = "😀a   +\tb\nc";
    let source = Source::new(sql, sql, -7, None);
    let first = source.snippet(7).unwrap();
    let second = source.snippet(7 + sql.find('b').unwrap()).unwrap();
    assert_eq!(first, "😀a + b");
    assert_eq!(second, first);
    assert_eq!(first.as_ptr(), second.as_ptr());
    assert!(source.snippet(8).is_none());
}

impl State<'_, '_> {
    fn edge(&mut self, kind: &str, target: &str, provenance: &str) -> String {
        let owner = text(self.routine, "id");
        let id = format!("{kind}|{owner}|{target}");
        if !self.known.contains(&id) && self.added.insert(id.clone()) {
            self.changes.edges.push(
                json!({"id":id,"kind":kind,"source":owner,"target":target,"provenance":provenance}),
            );
        }
        id
    }

    fn proof(
        &mut self,
        kind: &str,
        target: &str,
        source: &Source,
        location: usize,
        parts: &[&str],
    ) -> Option<()> {
        let id = self.edge(kind, target, "parsed");
        let snippet = source.snippet(location)?;
        let mut proof = json!({"id":format!("e{}",self.changes.proofs.len()),"ownerId":self.routine["id"],
            "relationshipId":id,"provenance":"parsed","snippet":snippet});
        if source.evidence.definition_start.is_some() {
            let (start, end) = source.identifier(location, parts)?;
            proof["start"] = json!(source.evidence.position(start)?);
            proof["end"] = json!(source.evidence.position(end)?);
        }
        self.changes.proofs.push(proof);
        Some(())
    }

    fn column(
        &mut self,
        kind: &str,
        relation: &str,
        name: &str,
        source: &Source,
        location: usize,
        parts: &[&str],
    ) -> Option<()> {
        let id = self
            .indexes
            .columns
            .get(relation)?
            .iter()
            .find(|c| c["name"] == name)?["id"]
            .as_str()?;
        self.precise.insert((kind.into(), relation.into()));
        self.proof(kind, id, source, location, parts)
    }

    fn modifies(&mut self, field: Option<&str>) -> Option<()> {
        for rel in self.trigger_tables.clone() {
            for col in self.indexes.columns.get(rel.as_str())? {
                if field.is_none_or(|name| col["name"] == name) {
                    self.edge("modifies", col["id"].as_str()?, "fallback");
                }
            }
        }
        Some(())
    }

    fn trigger_writes(&mut self, f: &Value) -> Option<()> {
        if self.trigger_tables.is_empty() {
            return Some(());
        }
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
                        for field in array(&n[key]["PLpgSQL_row"]["fields"]) {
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

    fn returned_copy(&mut self, f: &Value, mut initial: HashSet<u64>) -> Option<()> {
        if self.trigger_tables.is_empty() {
            return Some(());
        }
        let datums = f["datums"].as_array()?;
        let mut copy = None;
        let mut fields = Vec::new();
        for stmt in array(&f["action"]["PLpgSQL_stmt_block"]["body"]) {
            if let Some(ret) = stmt.get("PLpgSQL_stmt_return") {
                if let Some(id) = copy {
                    let name = text(&datums[id as usize]["PLpgSQL_rec"], "refname");
                    if text(&ret["expr"]["PLpgSQL_expr"], "query")
                        .trim()
                        .eq_ignore_ascii_case(name)
                        // PG18 omits the expression for a direct variable return.
                        || (ret["expr"].is_null() && self.command_position(ret, "return", name).is_some())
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
                    let sql = text(&assign["expr"]["PLpgSQL_expr"], "query");
                    let toks = super::tokens(sql)?;
                    if let [lhs, op, rhs] = toks.as_slice()
                        && super::identifier(lhs).as_deref()
                            == datum["PLpgSQL_rec"]["refname"].as_str()
                        && matches!(&sql[op.range.clone()], ":=" | "=")
                        && (super::keyword(rhs, "new") || super::keyword(rhs, "old"))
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
        self.changes
            .diagnostics
            .push(json!({"ownerId":self.routine["id"],"identifier":identifier,
            "reason":"missing","snippet":snippet.chars().take(240).collect::<String>()}));
    }

    fn fragment(
        &mut self,
        parser: &mut Parser,
        expr: &Value,
        dynamic: bool,
        perform: bool,
    ) -> Option<()> {
        self.fragment_at(parser, expr, dynamic, perform, None)
    }

    fn fragment_at(
        &mut self,
        parser: &mut Parser,
        expr: &Value,
        dynamic: bool,
        perform: bool,
        position: Option<usize>,
    ) -> Option<()> {
        let sql = expr["query"].as_str()?;
        let mode = expr["parseMode"].as_i64().unwrap_or(0);
        let definition = text(self.routine, "definition");
        let (input, delta) = match mode {
            0 | 1 => (sql.to_owned(), 0),
            2 => (format!("SELECT {sql}"), -7),
            3..=5 => {
                let spans = parser.scan(sql)?;
                let [_, end] = *spans
                    .iter()
                    .find(|[a, b]| matches!(&sql[*a..*b], "=" | ":="))?;
                if sql[..end].contains('[') {
                    return None;
                }
                (format!("SELECT {}", &sql[end..]), end as isize - 7)
            }
            _ => return None,
        };
        let source = if perform {
            let args = sql.strip_prefix("SELECT")?.trim_start();
            Source::new(
                args,
                definition,
                -((sql.len() - args.len()) as isize),
                position,
            )
        } else {
            Source::new(sql, definition, delta, position)
        };
        let Some(tree) = parser.sql(&input) else {
            if !parser.sql_rejected(&input)? {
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
        let query = &tree["stmts"][0]["stmt"]["SelectStmt"];
        fn needs_scoped_query(v: &Value) -> bool {
            match v {
                Value::Object(map) => {
                    map.contains_key("withClause")
                        || map.contains_key("returningList")
                        || map.values().any(needs_scoped_query)
                }
                Value::Array(list) => list.iter().any(needs_scoped_query),
                _ => false,
            }
        }
        let complex = needs_scoped_query(&tree)
            || array(&query["fromClause"])
                .iter()
                .any(|f| f.get("JoinExpr").is_some() || f.get("RangeSubselect").is_some());
        if complex {
            if source.delta != 0 || dynamic {
                return None;
            }
            // Assignment rewriting can change the text even with a zero offset.
            let tree = if input == source.evidence.sql {
                tree
            } else {
                parser.sql(source.evidence.sql)?
            };
            return self.scoped_query(parser, &source, &tree);
        }
        self.statements(&tree, &source)?;
        if dynamic {
            let arg = &tree["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"];
            if let Some(command) = arg["A_Const"]["sval"]["sval"].as_str() {
                let Some(commands) = parser.sql(command) else {
                    if !parser.sql_rejected(command)? {
                        return None;
                    }
                    self.diagnostic("EXECUTE", sql);
                    return Some(());
                };
                let mut src = Source::new(command, definition, 0, None);
                if !sql.contains(command) {
                    src.evidence.definition_start = None;
                }
                let old = std::mem::take(&mut self.variables);
                let tables = std::mem::take(&mut self.trigger_tables);
                let outcome = self.statements(&commands, &src);
                self.variables = old;
                self.trigger_tables = tables;
                outcome?;
            } else {
                self.diagnostic("EXECUTE", sql);
            }
        }
        Some(())
    }

    fn scoped_query(&mut self, parser: &mut Parser, src: &Source, tree: &Value) -> Option<()> {
        let mut r = self.routine.clone();
        r["body"] = src.evidence.sql.into();
        r["plVariables"] = json!(self.variables);
        r["plConflict"] = json!(self.conflict);
        // The SQL resolver binds the declared parameters. Append the current
        // PL locals after positional parameters, retaining their row types.
        let mut names = array(&r["argNames"]).to_vec();
        let mut relations = array(&r["argRelations"]).to_vec();
        names.resize(relations.len(), Value::Null);
        for (name, rows) in &self.variables {
            if name.starts_with('$') || names.iter().any(|v| v == name) {
                continue;
            }
            if rows.len() > 1 {
                continue;
            }
            names.push(name.clone().into());
            relations.push(rows.first().cloned().unwrap_or_default().into());
        }
        r["argNames"] = names.into();
        r["argRelations"] = relations.into();
        let mut result = Changes::default();
        super::query::routine_tree(
            self.catalog,
            parser,
            &r,
            tree,
            &mut result,
            &mut Default::default(),
        )?;
        for edge in result.edges {
            let kind = edge["kind"].as_str()?;
            let target = edge["target"].as_str()?;
            if kind == "reads" && self.indexes.objects.contains_key(target) {
                self.whole.insert((kind.into(), target.into()));
                if edge["provenance"] == "fallback" {
                    self.uncertain.insert(target.into());
                }
                continue;
            }
            if let Some(parent) = self.catalog.column_parent(target) {
                self.precise.insert((kind.into(), parent.into()));
            }
            self.edge(kind, target, edge["provenance"].as_str()?);
        }
        for mut proof in result.proofs {
            proof["id"] = json!(format!("e{}", self.changes.proofs.len()));
            self.changes.proofs.push(proof);
        }
        self.changes.diagnostics.extend(result.diagnostics);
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
                                text(&n["expr"]["PLpgSQL_expr"], "query")
                                    .trim()
                                    .to_ascii_lowercase()
                                    .as_str(),
                                "new" | "old"
                            ) => {}
                    "PLpgSQL_expr" => self.fragment(parser, n, dynamic, false)?,
                    "PLpgSQL_stmt_if" => {
                        for key in ["cond", "then_body", "elsif_list", "else_body"] {
                            self.walk(parser, &n[key], false)?;
                        }
                    }
                    "PLpgSQL_stmt_perform" => {
                        let expr = &n["expr"]["PLpgSQL_expr"];
                        let tail = expr["query"].as_str()?.strip_prefix("SELECT")?.trim_start();
                        let position = self.command_position(n, "perform", tail)?;
                        self.fragment_at(parser, expr, false, true, Some(position))?
                    }
                    "PLpgSQL_stmt_call" if n["is_call"] == true => {
                        let sql = n["expr"]["PLpgSQL_expr"]["query"].as_str()?;
                        let tree = parser.sql(sql)?;
                        let f = &tree["stmts"][0]["stmt"]["CallStmt"]["funccall"];
                        let start = f["location"].as_u64()? as usize;
                        let tail = sql.get(start..)?;
                        let position = self.command_position(n, "call", tail)?;
                        let src = Source::new(
                            tail,
                            text(self.routine, "definition"),
                            -(start as isize),
                            Some(position),
                        );
                        self.procedure(f, &src)?;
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

    fn command_position(
        &mut self,
        stmt: &Value,
        command: &'static str,
        tail: &str,
    ) -> Option<usize> {
        let line = stmt["lineno"].as_u64()? as usize;
        let commands = self.commands.get_or_insert_with(|| {
            Commands::new(
                text(self.routine, "body"),
                text(self.routine, "definition"),
                self.body_spans,
            )
        });
        commands.position(line, command, tail)
    }

    fn block(&mut self, parser: &mut Parser, n: &Value) -> Option<()> {
        let outer = self.variables.clone();
        let triggers = self.trigger_vars.clone();
        let decls = self
            .declarations
            .remove(&(n["lineno"].as_u64().unwrap_or(0) as usize))
            .unwrap_or_default();
        let root = std::mem::take(&mut self.root);
        let mut copies = HashSet::new();
        let body = text(self.routine, "body");
        let def = text(self.routine, "definition");
        for d in decls {
            let rows = if let Some(var) = &d.alias {
                self.variables.get(var)?.clone()
            } else {
                let (i, value) = self
                    .datums
                    .get(&(d.name.as_str(), d.line as u64))
                    .copied()??;
                if !value["default_val"].is_null() {
                    self.walk(parser, &value["default_val"], false)?;
                } else if d.typ == ["record"]
                    && let Some(range) = d.initializer.clone()
                {
                    let expr = &body[range.clone()];
                    let position = unique_offset(def, body)
                        .map(|i| def[..i + range.start].encode_utf16().count());
                    self.fragment_at(
                        parser,
                        &json!({"query":expr,"parseMode":2}),
                        false,
                        false,
                        position,
                    )?;
                    if self
                        .trigger_vars
                        .contains(&expr.trim().to_ascii_lowercase())
                    {
                        copies.insert(i as u64);
                    }
                }
                if !value["cursor_explicit_expr"].is_null() {
                    let vars = self.variables.clone();
                    if let Some(idx) = value["cursor_explicit_argrow"].as_u64() {
                        for f in
                            array(&self.function["datums"][idx as usize]["PLpgSQL_row"]["fields"])
                        {
                            self.variables.insert(f["name"].as_str()?.into(), vec![]);
                        }
                    }
                    self.walk(parser, &value["cursor_explicit_expr"], false)?;
                    self.variables = vars;
                }
                self.row_types
                    .resolve(self.routine, &d)
                    .into_iter()
                    .collect()
            };
            if let Some(label) = d.label {
                self.variables
                    .insert(format!("{label}\0{}", d.name), rows.clone());
            }
            self.trigger_vars.remove(&d.name);
            self.variables.insert(d.name, rows);
        }
        if root {
            self.returned_copy(self.function, copies)?;
        }
        self.walk(parser, &n["body"], false)?;
        if !n["exceptions"].is_null() {
            for name in ["sqlstate", "sqlerrm"] {
                self.variables.insert(name.into(), vec![]);
            }
            self.walk(parser, &n["exceptions"], false)?;
        }
        self.variables = outer;
        self.trigger_vars = triggers;
        Some(())
    }
}

pub(super) fn analyze<'c>(
    catalog: &super::query::Catalog<'c>,
    parser: &mut Parser,
    r: &Value,
    changes: &mut Changes,
    batch: &mut Batch<'c>,
    known: &HashSet<String>,
) -> Option<()> {
    let capture = catalog.capture;
    let body = text(r, "body");
    let spans = parser.scan(body);
    let decls = match spans
        .as_deref()
        .and_then(|spans| declarations::scan(body, spans))
    {
        Some(decls) => decls,
        None => match parser.pl_error(text(r, "definition")) {
            Err(error)
                if error != "native parser unavailable"
                    && !error.ends_with("is not a known variable") =>
            {
                return super::fallback::analyze(capture, parser, r, changes);
            }
            _ => return None,
        },
    };
    let row_types = batch
        .row_types
        .get_or_init(|| declarations::RowTypes::new(capture));
    let tree = match declarations::parse(capture, row_types, r, parser, &decls)? {
        Ok(tree) => tree,
        Err(()) => return super::fallback::analyze(capture, parser, r, changes),
    };
    let f = &tree.as_array()?.first()?["PLpgSQL_function"];
    let indexes = match &mut batch.indexes {
        Some(indexes) => indexes,
        None => batch.indexes.insert(Indexes::new(&capture.snapshot)?),
    };
    let tables = indexes.trigger_tables(&r["id"])?;
    // Include edges appended by intervening SQL or fallback analysis.
    for edge in &changes.edges[batch.indexed_edges..] {
        if let Some(id) = edge["id"].as_str()
            && !known.contains(id)
        {
            batch.added.insert(id.to_owned());
        }
    }
    let mut s = State {
        capture,
        row_types,
        catalog,
        routine: r,
        changes,
        variables: HashMap::new(),
        indexes,
        trigger_tables: tables,
        known,
        added: &mut batch.added,
        whole: BTreeSet::new(),
        precise: HashSet::new(),
        uncertain: HashSet::new(),
        conflict: match text(r, "variableConflict").to_ascii_lowercase().as_str() {
            "use_column" => "use_column",
            "use_variable" => "use_variable",
            _ => "error",
        }
        .into(),
        declarations: HashMap::new(),
        datums: HashMap::with_capacity(decls.len()),
        trigger_vars: HashSet::new(),
        body_spans: spans.as_deref()?,
        commands: None,
        root: true,
        function: f,
    };
    for line in body
        .lines()
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with('#'))
    {
        if let Some(mode) = line.strip_prefix("#variable_conflict").map(str::trim) {
            s.conflict = mode.to_ascii_lowercase();
        }
    }
    let datums = array(&f["datums"]);
    for (i, d) in datums.iter().enumerate() {
        let Some(value) = d.get("PLpgSQL_rec").or_else(|| d.get("PLpgSQL_var")) else {
            continue;
        };
        let Some(name) = value["refname"].as_str() else {
            continue;
        };
        if value["lineno"].is_null() {
            if s.variables.insert(name.into(), vec![]).is_some() {
                return None;
            }
        } else if !decls.is_empty()
            && let Some(line) = value["lineno"].as_u64()
        {
            // Same-line duplicates are ambiguous only if the block references them.
            s.datums
                .entry((name, line))
                .and_modify(|entry| *entry = None)
                .or_insert(Some((i, value)));
        }
    }
    for (i, rel) in array(&r["argRelations"]).iter().enumerate() {
        let rows = rel
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();
        s.variables.insert(format!("${}", i + 1), rows.clone());
        if let Some(name) = r["argNames"][i].as_str() {
            s.variables.insert(name.into(), rows);
        }
    }
    for name in ["new", "old"] {
        if !s.trigger_tables.is_empty() {
            s.variables.insert(name.into(), s.trigger_tables.clone());
            s.trigger_vars.insert(name.into());
        }
    }
    for decl in decls {
        s.declarations.entry(decl.block).or_default().push(decl);
    }
    s.trigger_writes(f)?;
    s.walk(parser, &f["action"], false)?;
    if !s.declarations.is_empty() {
        return None;
    }
    for (kind, rel) in std::mem::take(&mut s.whole) {
        if kind == "reads" && s.uncertain.contains(&rel) {
            s.edge(&kind, &rel, "fallback");
        } else if !s.precise.contains(&(kind.clone(), rel.clone())) {
            s.edge(&kind, &rel, "parsed");
        }
    }
    batch.indexed_edges = s.changes.edges.len();
    Some(())
}
