use super::{Capture, Changes, Parser, Value, json};
use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap, HashSet};

mod declarations;
mod sql;

fn array(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

// All locations from libpg_query are byte offsets. Evidence in snapshot v1
// uses UTF-16 offsets into the deparsed CREATE FUNCTION statement.
struct Source<'a> {
    sql: &'a str,
    delta: isize,
    offset: Option<usize>,
    lexemes: OnceCell<Option<Vec<super::Lexeme>>>,
}

impl<'a> Source<'a> {
    fn new(sql: &'a str, def: &str, delta: isize) -> Self {
        let offset = def.find(sql).filter(|i| Some(*i) == def.rfind(sql));
        Self {
            sql,
            delta,
            offset,
            lexemes: OnceCell::new(),
        }
    }

    fn identifier(&self, location: usize, parts: &[&str]) -> Option<(usize, usize)> {
        let pos = location.checked_add_signed(self.delta)?;
        let tokens = self
            .lexemes
            .get_or_init(|| super::tokens(self.sql))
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

    fn snippet(&self, location: usize) -> Option<String> {
        let pos = location.checked_add_signed(self.delta)?;
        let left = self.sql.get(..pos)?.rfind('\n').map_or(0, |i| i + 1);
        let right = self
            .sql
            .get(pos..)?
            .find('\n')
            .map_or(self.sql.len(), |i| pos + i);
        Some(
            self.sql[left..right]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(240)
                .collect(),
        )
    }
}

struct State<'a> {
    capture: &'a Capture,
    routine: &'a Value,
    changes: &'a mut Changes,
    variables: HashMap<String, Vec<String>>,
    objects: HashMap<&'a str, &'a Value>,
    columns: HashMap<&'a str, Vec<&'a Value>>,
    trigger_tables: Vec<String>,
    seen: HashSet<String>,
    whole: BTreeSet<(String, String)>,
    precise: HashSet<(String, String)>,
    uncertain: HashSet<String>,
    conflict: String,
    declarations: HashMap<usize, Vec<declarations::Declaration>>,
    function: &'a Value,
    root: bool,
    trigger_vars: HashSet<String>,
    commands: HashSet<usize>,
    calls: OnceCell<super::query::CallCatalog<'a>>,
}

impl<'a> State<'a> {
    fn edge(&mut self, kind: &str, target: &str, provenance: &str) -> String {
        let owner = text(self.routine, "id");
        let id = format!("{kind}|{owner}|{target}");
        if self.seen.insert(id.clone()) {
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
        if let Some(offset) = source.offset {
            let (start, end) = source.identifier(location, parts)?;
            let definition = text(self.routine, "definition");
            let start_units = definition.get(..offset)?.encode_utf16().count()
                + source.sql[..start].encode_utf16().count();
            proof["start"] = json!(start_units);
            proof["end"] = json!(start_units + source.sql[start..end].encode_utf16().count());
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
            for col in self.columns.get(rel.as_str())?.clone() {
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
        let new = f["new_varno"].as_u64()?;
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
        offset: Option<usize>,
    ) -> Option<()> {
        let sql = expr["query"].as_str()?;
        let mode = expr["parseMode"].as_i64().unwrap_or(0);
        let definition = text(self.routine, "definition");
        let (input, mut source) = match mode {
            0 | 1 => (sql.to_owned(), Source::new(sql, definition, 0)),
            2 => (format!("SELECT {sql}"), Source::new(sql, definition, -7)),
            3..=5 => {
                let spans = parser.scan(sql)?;
                let [_, end] = *spans
                    .iter()
                    .find(|[a, b]| matches!(&sql[*a..*b], "=" | ":="))?;
                if sql[..end].contains('[') {
                    return None;
                }
                (
                    format!("SELECT {}", &sql[end..]),
                    Source::new(sql, definition, end as isize - 7),
                )
            }
            _ => return None,
        };
        if perform {
            let args = sql.strip_prefix("SELECT")?.trim_start();
            source = Source::new(args, definition, -((sql.len() - args.len()) as isize));
        }
        if let Some(i) = offset {
            source.offset = Some(i);
        }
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
            self.scoped_query(parser, &source)?;
        } else {
            self.statements(&tree, &source)?;
        }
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
                let mut src = Source::new(command, definition, 0);
                if !sql.contains(command) {
                    src.offset = None;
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

    fn scoped_query(&mut self, parser: &mut Parser, src: &Source) -> Option<()> {
        let mut r = self.routine.clone();
        r["body"] = src.sql.into();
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
        super::query::routine(self.capture, parser, &r, &mut result)?;
        for edge in result.edges {
            let kind = edge["kind"].as_str()?;
            let target = edge["target"].as_str()?;
            if kind == "reads" && self.objects.contains_key(target) {
                self.whole.insert((kind.into(), target.into()));
                if edge["provenance"] == "fallback" {
                    self.uncertain.insert(target.into());
                }
                continue;
            }
            if let Some(column) = array(&self.capture.snapshot["columns"])
                .iter()
                .find(|c| c["id"] == target)
            {
                self.precise
                    .insert((kind.into(), column["objectId"].as_str()?.into()));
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
                        let offset = self.command_offset(parser, n, "perform", tail)?;
                        self.fragment_at(parser, expr, false, true, Some(offset))?
                    }
                    "PLpgSQL_stmt_call" if n["is_call"] == true => {
                        let sql = n["expr"]["PLpgSQL_expr"]["query"].as_str()?;
                        let tree = parser.sql(sql)?;
                        let f = &tree["stmts"][0]["stmt"]["CallStmt"]["funccall"];
                        let start = f["location"].as_u64()? as usize;
                        let tail = sql.get(start..)?;
                        let offset = self.command_offset(parser, n, "call", tail)?;
                        let mut src =
                            Source::new(tail, text(self.routine, "definition"), -(start as isize));
                        src.offset = Some(offset);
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

    fn command_offset(
        &mut self,
        parser: &mut Parser,
        stmt: &Value,
        command: &str,
        tail: &str,
    ) -> Option<usize> {
        let body = text(self.routine, "body");
        let def = text(self.routine, "definition");
        let offset = def.find(body).filter(|i| Some(*i) == def.rfind(body))?;
        let line = stmt["lineno"].as_u64()? as usize;
        let spans = parser.scan(body)?;
        for pair in spans.windows(2) {
            let [start, end] = pair[0];
            let tail_start = pair[1][0];
            if body[start..end].eq_ignore_ascii_case(command)
                && !self.commands.contains(&start)
                && body[..start].bytes().filter(|b| *b == b'\n').count() + 1 == line
                && body[end..tail_start]
                    .bytes()
                    .all(|b| b.is_ascii_whitespace())
                && body[tail_start..].starts_with(tail)
                && spans
                    .get(spans.partition_point(|[a, _]| *a < tail_start + tail.len()))
                    .is_some_and(|[a, b]| &body[*a..*b] == ";")
            {
                self.commands.insert(start);
                return Some(offset + tail_start);
            }
        }
        None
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
                let mut datums = array(&self.function["datums"])
                    .iter()
                    .enumerate()
                    .filter_map(|(i, entry)| {
                        let value = entry
                            .get("PLpgSQL_rec")
                            .or_else(|| entry.get("PLpgSQL_var"))?;
                        (value["refname"] == d.name
                            && value["lineno"].as_u64() == Some(d.line as u64))
                        .then_some((i, value))
                    });
                let (i, value) = datums.next()?;
                if datums.next().is_some() {
                    return None;
                }
                if !value["default_val"].is_null() {
                    self.walk(parser, &value["default_val"], false)?;
                } else if d.typ == ["record"]
                    && let Some(range) = d.initializer.clone()
                {
                    let expr = &body[range.clone()];
                    let offset = def
                        .find(body)
                        .filter(|i| Some(*i) == def.rfind(body))
                        .map(|i| i + range.start);
                    self.fragment_at(
                        parser,
                        &json!({"query":expr,"parseMode":2}),
                        false,
                        false,
                        offset,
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
                declarations::row_relation(self.capture, self.routine, &d)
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

pub(super) fn analyze(
    capture: &Capture,
    parser: &mut Parser,
    r: &Value,
    changes: &mut Changes,
) -> Option<()> {
    let body = text(r, "body");
    let decls = match declarations::scan(parser, body) {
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
    let tree = match declarations::parse(capture, r, parser, &decls)? {
        Ok(tree) => tree,
        Err(()) => return super::fallback::analyze(capture, parser, r, changes),
    };
    let f = &tree.as_array()?.first()?["PLpgSQL_function"];
    let snap = &capture.snapshot;
    let mut objects = HashMap::new();
    for o in array(&snap["objects"]) {
        objects.insert(o["id"].as_str()?, o);
    }
    let mut cols = HashMap::<_, Vec<_>>::new();
    for c in array(&snap["columns"]) {
        cols.entry(c["objectId"].as_str()?).or_default().push(c);
    }
    let mut tables = Vec::new();
    for e in array(&snap["relationships"]) {
        if e["kind"] == "executes" && e["target"] == r["id"] {
            let rel = objects.get(e["source"].as_str()?)?["parentId"]
                .as_str()?
                .to_owned();
            if !tables.contains(&rel) {
                tables.push(rel);
            }
        }
    }
    let seen = array(&snap["relationships"])
        .iter()
        .chain(&changes.edges)
        .filter_map(|e| e["id"].as_str().map(str::to_owned))
        .collect();
    let mut s = State {
        capture,
        routine: r,
        changes,
        variables: HashMap::new(),
        objects,
        columns: cols,
        trigger_tables: tables,
        seen,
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
        trigger_vars: HashSet::new(),
        commands: HashSet::new(),
        calls: OnceCell::new(),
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
    for d in datums {
        for tag in ["PLpgSQL_var", "PLpgSQL_rec"] {
            let v = &d[tag];
            if !v["lineno"].is_null() {
                continue;
            }
            if let Some(name) = v["refname"].as_str()
                && s.variables.insert(name.into(), vec![]).is_some()
            {
                return None;
            }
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
    Some(())
}
