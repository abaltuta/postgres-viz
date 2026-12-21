use super::{Source, State, Value, array, text};

#[test]
fn calls_distinguish_column_and_whole_row_overloads() {
    use super::super::{Parser, analyze, query, tests::fixture};
    use serde_json::json;

    let body =
        "BEGIN PERFORM s.pick(e.actor) FROM s.events e; PERFORM s.pick(e) FROM s.events e; END";
    let mut cap = fixture("plpgsql", body);
    cap.snapshot["columns"][1]["typeOID"] = json!("23");
    cap.metadata
        .push(("type_shape".into(), json!({"relation":"r1","oid":"50001"})));
    // A competing cast requires resolving the exact input type for each call.
    cap.metadata.extend(crate::catalog::call_type_fixture(&[
        r#"{"schema":"s","name":"pick","oid":"50002","castTarget":true,"visible":false,"stringType":false}"#,
    ]));
    for (id, oid) in [("scalar", "23"), ("whole", "50001")] {
        cap.metadata.push((
            "routine".into(),
            json!({"id":id,"kind":"f","schema":"s","name":"pick","inputCount":1,"inputTypes":oid,"argTypes":[oid]}),
        ));
    }
    let changes = analyze(&query::Catalog::new(&cap), &mut Parser::new()).unwrap();
    assert!(changes.diagnostics.is_empty());
    let targets: Vec<_> = changes
        .edges
        .iter()
        .filter(|edge| edge["kind"] == "calls")
        .map(|edge| text(edge, "target"))
        .collect();
    assert_eq!(targets, ["scalar", "whole"]);
}

struct Binding {
    name: String,
    relation: Option<String>,
    output: Vec<String>,
}

fn names(v: &Value) -> Option<Vec<&str>> {
    v.as_array()?
        .iter()
        .map(|x| {
            x["String"]["sval"]
                .as_str()
                .or_else(|| x.get("A_Star").map(|_| "*"))
        })
        .collect()
}

impl State<'_, '_> {
    pub(super) fn procedure(&mut self, f: &Value, source: &Source) -> Option<()> {
        let parts = names(&f["funcname"])?;
        let catalog = self.catalog.calls();
        let (diags, target) = catalog.parsed_call(self.capture, self.routine, f, true, None)?;
        self.changes.diagnostics.extend(diags);
        let Some((id, slots)) = target else {
            return self.expr(&f["args"], source, None);
        };
        self.proof(
            "calls",
            &id,
            source,
            f["location"].as_u64()? as usize,
            &parts,
        )?;
        for (arg, (_, mode)) in array(&f["args"]).iter().zip(slots) {
            let arg = arg["NamedArgExpr"].get("arg").unwrap_or(arg);
            if matches!(mode.as_str(), "o" | "b") {
                if arg.get("ParamRef").is_some() {
                    if mode == "o" {
                        continue;
                    }
                } else if let Some(column) = arg.get("ColumnRef") {
                    let parts = names(&column["fields"])?;
                    let (name, field) = match parts.as_slice() {
                        [name] => (name.to_string(), None),
                        [label, var] if self.variables.contains_key(&format!("{label}\0{var}")) => {
                            (format!("{label}\0{var}"), None)
                        }
                        [var, field] => (var.to_string(), Some(*field)),
                        [label, var, field] => (format!("{label}\0{var}"), Some(*field)),
                        _ => return None,
                    };
                    if self.variables.contains_key(&name) {
                        if self.trigger_vars.contains(&name) && (field.is_some() || name == "new") {
                            self.modifies(field)?;
                        }
                        if mode == "o" {
                            continue;
                        }
                    }
                }
            }
            self.expr(arg, source, None)?;
        }
        Some(())
    }

    fn relation(&self, n: &Value) -> Option<String> {
        let name = n["relname"].as_str()?;
        let schema = n["schemaname"].as_str();
        if schema.is_none()
            && self.routine["searchPath"].is_null()
            && self.capture.metadata.iter().any(|(k, r)| {
                matches!(k.as_str(), "hidden_relation" | "catalog_relation") && r == name
            })
        {
            return None;
        }
        let mut rows = self
            .indexes
            .relations
            .get(name)?
            .iter()
            .filter(|r| schema.is_none_or(|s| r["schema"] == s));
        if schema.is_none()
            && let Some(path) = self.routine["searchPath"].as_array()
        {
            for entry in path {
                if matches!(entry.as_str(), Some("$user" | "pg_temp")) {
                    return None;
                }
                if let Some(row) = rows.clone().find(|r| r["schema"] == *entry) {
                    return Some(text(row, "id").into());
                }
            }
            return None;
        }
        let row = rows.next()?;
        rows.next().is_none().then(|| text(row, "id").into())
    }

    fn range(&self, n: &Value) -> Option<Binding> {
        if !n["alias"]["colnames"].is_null() {
            return None;
        }
        Some(Binding {
            name: n["alias"]["aliasname"]
                .as_str()
                .unwrap_or(n["relname"].as_str()?)
                .into(),
            relation: Some(self.relation(n)?),
            output: vec![],
        })
    }

    fn bind_ref(&mut self, n: &Value, source: &Source, range: Option<&Binding>) -> Option<()> {
        let parts = names(&n["fields"])?;
        let loc = n["location"].as_u64()? as usize;
        if let Some(range) = range {
            if (parts.as_slice() == [range.name.as_str()]
                || parts.as_slice() == ["*"]
                || parts.as_slice() == [range.name.as_str(), "*"])
                && let Some(rel) = &range.relation
            {
                if self.variables.contains_key(parts[0]) {
                    return None;
                }
                for col in self.indexes.columns.get(rel.as_str())? {
                    self.column("reads", rel, col["name"].as_str()?, source, loc, &parts)?;
                }
                return Some(());
            }
            let col = match parts.as_slice() {
                [name] => Some(*name),
                [prefix, name] if *prefix == range.name => Some(*name),
                _ => None,
            };
            if let Some(name) = col {
                if let Some(rel) = &range.relation {
                    if self
                        .indexes
                        .columns
                        .get(rel.as_str())?
                        .iter()
                        .any(|c| c["name"] == name)
                    {
                        if self.variables.contains_key(parts[0]) {
                            match self.conflict.as_str() {
                                "use_variable" => {
                                    return self.variable_ref(
                                        parts[0],
                                        parts.get(1).copied(),
                                        source,
                                        loc,
                                        &parts,
                                    );
                                }
                                "use_column" => {}
                                _ => return None,
                            }
                        }
                        return self.column("reads", rel, name, source, loc, &parts);
                    }
                } else if range.output.is_empty() {
                    if parts.len() > 1 {
                        self.diagnostic(&parts.join("."), source.snippet(loc)?);
                    }
                    return Some(());
                } else if range.output.iter().any(|col| col == name) {
                    return Some(());
                }
            }
        }
        let (var, field) = match parts.as_slice() {
            [var] => (*var, None),
            [var, field] => (*var, Some(*field)),
            [label, var, field] => {
                return self.variable_ref(
                    &format!("{label}\0{var}"),
                    Some(field),
                    source,
                    loc,
                    &parts,
                );
            }
            _ => return None,
        };
        self.variable_ref(var, field, source, loc, &parts)
    }

    fn variable_ref(
        &mut self,
        var: &str,
        field: Option<&str>,
        source: &Source,
        loc: usize,
        parts: &[&str],
    ) -> Option<()> {
        let values = self.variables.get(var)?.clone();
        for relation in values {
            if let Some(field) = field {
                self.column("reads", &relation, field, source, loc, parts)?;
            } else {
                for col in self.indexes.columns.get(relation.as_str())? {
                    self.column(
                        "reads",
                        &relation,
                        col["name"].as_str()?,
                        source,
                        loc,
                        parts,
                    )?;
                }
            }
        }
        Some(())
    }

    fn call(&mut self, n: &Value, source: &Source, range: Option<&Binding>) -> Option<()> {
        let parts = names(&n["funcname"])?;
        let name = *parts.last()?;
        let argc = array(&n["args"]).len() as u64;
        if ["over", "agg_order", "agg_filter", "func_variadic"]
            .iter()
            .any(|k| !n[*k].is_null())
        {
            return None;
        }
        if parts.len() > 2 {
            return None;
        }
        let catalog = self.catalog.calls();
        let mut arg_type = None;
        if argc == 1 {
            let arg = &n["args"][0];
            let actual = arg["NamedArgExpr"].get("arg").unwrap_or(arg);
            let before = self.changes.proofs.len();
            self.expr(actual, source, range)?;
            if let Some(fields) = actual["ColumnRef"]["fields"].as_array() {
                let first = fields.first()?["String"]["sval"].as_str()?;
                let range_rel = range
                    .filter(|b| b.name == first)
                    .and_then(|b| b.relation.as_deref());
                let row = if fields.len() == 1
                    && let Some(rel) = range_rel
                    && !self
                        .indexes
                        .columns
                        .get(rel)?
                        .iter()
                        .any(|c| c["name"] == first)
                {
                    Some(rel)
                } else if fields.len() == 1
                    && let Some([rel]) = self.variables.get(first).map(Vec::as_slice)
                {
                    Some(rel.as_str())
                } else {
                    None
                };
                if let Some(row) = row {
                    if parts.len() == 1
                        && self
                            .indexes
                            .columns
                            .get(row)?
                            .iter()
                            .any(|c| c["name"] == name)
                    {
                        return None;
                    }
                    arg_type = catalog.relation_types.get(row).copied();
                } else if let [proof] = &self.changes.proofs[before..] {
                    let id = proof["relationshipId"].as_str()?.rsplit('|').next()?;
                    arg_type = catalog.columns.get(id).copied();
                }
            }
            if arg_type.is_none()
                && actual.get("A_Const").is_none()
                && actual.get("TypeCast").is_none()
                && catalog.has_type(name)
            {
                return None;
            }
        }
        let (diags, target) =
            catalog.parsed_call(self.capture, self.routine, n, false, arg_type)?;
        self.changes.diagnostics.extend(diags);
        if let Some((id, _)) = target {
            self.proof(
                "calls",
                &id,
                source,
                n["location"].as_u64()? as usize,
                &parts,
            )?;
        }
        if argc != 1 {
            for a in array(&n["args"]) {
                self.expr(a, source, range)?;
            }
        }
        Some(())
    }

    fn expr(&mut self, v: &Value, source: &Source, range: Option<&Binding>) -> Option<()> {
        if let Some(a) = v.as_array() {
            for x in a {
                self.expr(x, source, range)?;
            }
            return Some(());
        }
        let Some(m) = v.as_object() else {
            return Some(());
        };
        for (k, n) in m {
            match k.as_str() {
                "ColumnRef" => self.bind_ref(n, source, range)?,
                "A_Indirection" if !n["arg"]["ParamRef"].is_null() => {
                    let slot = &n["arg"]["ParamRef"];
                    let fields = names(&n["indirection"])?;
                    let [field] = fields.as_slice() else {
                        return None;
                    };
                    let key = format!("${}", slot["number"].as_u64()?);
                    self.variable_ref(
                        &key,
                        Some(field),
                        source,
                        slot["location"].as_u64()? as usize,
                        &[&key, field],
                    )?;
                }
                "FuncCall" => self.call(n, source, range)?,
                "ParamRef" => {
                    if n["number"].as_u64()? == 0 {
                        return None;
                    }
                    if self
                        .variables
                        .get(&format!("${}", n["number"]))
                        .is_some_and(|v| !v.is_empty())
                    {
                        return None;
                    }
                }
                "A_Const" | "SQLValueFunction" | "String" | "Integer" | "Float" | "Boolean" => {}
                "TypeCast"
                    if n["arg"]["RowExpr"]["args"].as_array().is_some_and(|args| {
                        args.iter().all(|arg| arg.get("A_Const").is_some())
                    }) => {}
                "A_Expr" => {
                    self.expr(&n["lexpr"], source, range)?;
                    self.expr(&n["rexpr"], source, range)?;
                }
                "NullTest" | "BooleanTest" => self.expr(&n["arg"], source, range)?,
                "BoolExpr" | "CoalesceExpr" => self.expr(&n["args"], source, range)?,
                "SubLink"
                    if range.is_none()
                        && matches!(text(n, "subLinkType"), "EXPR_SUBLINK" | "EXISTS_SUBLINK") =>
                {
                    let q = &n["subselect"]["SelectStmt"];
                    // EXISTS resolves target expressions for row cardinality only.
                    if n["subLinkType"] == "EXISTS_SUBLINK"
                        && !array(&q["targetList"])
                            .iter()
                            .all(|v| !v["ResTarget"]["val"]["A_Const"].is_null())
                    {
                        return None;
                    }
                    self.select(q, source)?;
                }
                "CaseExpr" => {
                    self.expr(&n["arg"], source, range)?;
                    for arm in array(&n["args"]) {
                        self.expr(&arm["CaseWhen"]["expr"], source, range)?;
                    }
                    self.expr(&n["defresult"], source, range)?;
                    for arm in array(&n["args"]) {
                        self.expr(&arm["CaseWhen"]["result"], source, range)?;
                    }
                }
                "ResTarget" => self.expr(&n["val"], source, range)?,
                "NamedArgExpr" => self.expr(&n["arg"], source, range)?,
                "List" => self.expr(&n["items"], source, range)?,
                // Casting a composite can consume different columns. Leave it to the full resolver.
                _ => return None,
            }
        }
        Some(())
    }

    fn select(&mut self, n: &Value, source: &Source) -> Option<usize> {
        for k in n.as_object()?.keys() {
            if !matches!(
                k.as_str(),
                "targetList"
                    | "fromClause"
                    | "whereClause"
                    | "groupClause"
                    | "havingClause"
                    | "valuesLists"
                    | "limitOption"
                    | "op"
            ) {
                return None;
            }
        }
        if n["op"].as_str().is_some_and(|v| v != "SETOP_NONE") {
            return None;
        }
        let from = array(&n["fromClause"]);
        let binding = match from {
            [] => None,
            [f] if !f["RangeVar"].is_null() => {
                let rv = &f["RangeVar"];
                let name = rv["relname"].as_str()?;
                let alias = rv["alias"]["aliasname"].as_str().unwrap_or(name);
                let b = if rv["schemaname"].is_null()
                    && let Some(target) = self.routine["transitionRelations"][name].as_str()
                {
                    Binding {
                        name: alias.to_owned(),
                        relation: (!target.is_empty()).then(|| target.to_owned()),
                        output: vec![],
                    }
                } else if let Some(binding) = self.range(rv) {
                    binding
                } else if rv["schemaname"].is_null() && self.routine["searchPath"].is_null() {
                    let ids: Vec<_> = array(&self.capture.snapshot["objects"])
                        .iter()
                        .filter(|o| {
                            o["name"] == name
                                && matches!(
                                    text(o, "kind"),
                                    "table" | "view" | "matview" | "foreign"
                                )
                        })
                        .map(|o| o["id"].clone())
                        .collect();
                    if ids.len() > 1
                        && !self
                            .capture
                            .metadata
                            .iter()
                            .any(|(k, r)| k == "catalog_relation" && r == name)
                    {
                        self.changes.diagnostics.push(
                            serde_json::json!({"ownerId":self.routine["id"],"identifier":name,
                            "reason":"ambiguous","snippet":name,"candidateIds":ids}),
                        );
                    }
                    Binding {
                        name: alias.to_owned(),
                        relation: None,
                        output: vec![],
                    }
                } else {
                    return None;
                };
                if let Some(rel) = &b.relation {
                    self.whole.insert(("reads".to_owned(), rel.clone()));
                }
                Some(b)
            }
            [f] if !f["RangeFunction"].is_null() => {
                let rf = &f["RangeFunction"];
                let functions = rf["functions"].as_array()?;
                let [fun] = functions.as_slice() else {
                    return None;
                };
                let call = &fun["List"]["items"][0]["FuncCall"];
                self.call(call, source, None)?;
                let output = names(&rf["alias"]["colnames"])?;
                // A captured composite-returning function can carry table-column origins.
                let parts = names(&call["funcname"])?;
                for (key, r) in &self.capture.metadata {
                    if key == "routine"
                        && r["name"] == *parts.last()?
                        && (parts.len() == 1 || r["schema"] == parts[0])
                        && r["returnType"] != "2249"
                    {
                        return None;
                    }
                }
                Some(Binding {
                    name: rf["alias"]["aliasname"].as_str()?.into(),
                    relation: None,
                    output: output.into_iter().map(str::to_owned).collect(),
                })
            }
            _ => return None,
        };
        for key in [
            "valuesLists",
            "targetList",
            "whereClause",
            "groupClause",
            "havingClause",
        ] {
            self.expr(&n[key], source, binding.as_ref())?;
        }
        let mut width = 0;
        for target in array(&n["targetList"]) {
            let val = &target["ResTarget"]["val"];
            if array(&val["ColumnRef"]["fields"])
                .last()
                .is_some_and(|f| f.get("A_Star").is_some())
            {
                let b = binding.as_ref()?;
                width += self.indexes.columns.get(b.relation.as_deref()?)?.len();
            } else {
                width += 1;
            }
        }
        if let Some(row) = array(&n["valuesLists"]).first() {
            width = array(&row["List"]["items"]).len();
        }
        Some(width)
    }

    fn targets(&mut self, list: &Value, rel: &str, kind: &str, source: &Source) -> Option<()> {
        let fields = list.as_array()?;
        if fields.is_empty() {
            return None;
        }
        for t in fields {
            let t = &t["ResTarget"];
            if !t["indirection"].is_null() {
                return None;
            }
            let name = t["name"].as_str()?;
            self.column(
                kind,
                rel,
                name,
                source,
                t["location"].as_u64()? as usize,
                &[name],
            )?;
        }
        Some(())
    }

    pub(super) fn statements(&mut self, tree: &Value, source: &Source) -> Option<()> {
        for stmt in tree["stmts"].as_array()? {
            let n = &stmt["stmt"];
            if let Some(q) = n.get("SelectStmt") {
                self.select(q, source)?;
            } else if let Some(q) = n.get("InsertStmt") {
                if !q["onConflictClause"].is_null()
                    || !q["withClause"].is_null()
                    || !q["returningList"].is_null()
                {
                    return None;
                }
                let rel = self.relation(&q["relation"])?;
                let width = self.select(&q["selectStmt"]["SelectStmt"], source)?;
                if q["cols"].is_null() {
                    let cols = self.indexes.columns.get(rel.as_str())?;
                    if width == 0 || width > cols.len() {
                        self.edge("inserts", &rel, "parsed");
                    } else {
                        for col in &cols[..width] {
                            self.edge("inserts", col["id"].as_str()?, "parsed");
                        }
                        self.precise.insert(("inserts".into(), rel));
                    }
                } else {
                    self.targets(&q["cols"], &rel, "inserts", source)?;
                }
            } else {
                let q = n.get("UpdateStmt").or_else(|| n.get("DeleteStmt"))?;
                if ["fromClause", "usingClause", "withClause", "returningList"]
                    .iter()
                    .any(|key| !q[*key].is_null())
                {
                    return None;
                }
                let range = self.range(&q["relation"])?;
                let rel = range.relation.as_deref()?;
                if n.get("DeleteStmt").is_some() {
                    self.whole.insert(("deletes".into(), rel.into()));
                } else {
                    self.targets(&q["targetList"], rel, "updates", source)?;
                    self.expr(&q["targetList"], source, Some(&range))?;
                }
                self.expr(&q["whereClause"], source, Some(&range))?;
            }
        }
        Some(())
    }
}
