use super::sql_json;
use pg_query::protobuf::{Token, node::Node};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

struct Edit {
    original: Range<usize>,
    parsed_end: usize,
    marker: String,
    replacement: String,
}

fn scan(sql: &str) -> Option<Vec<(Range<usize>, Token)>> {
    Some(
        pg_query::scan(sql)
            .ok()?
            .tokens
            .iter()
            .filter(|t| !matches!(t.token(), Token::SqlComment | Token::CComment))
            .map(|t| (t.start as usize..t.end as usize, t.token()))
            .collect(),
    )
}

fn edits(sql: &str, version: i32) -> Option<(String, Vec<Edit>)> {
    if version != 0 && version < 190000 {
        return None;
    }
    let tokens = scan(sql)?;
    let word = |i: usize| tokens.get(i).map_or("", |(r, _)| &sql[r.clone()]);
    let is = |i: usize, s: &str| word(i).eq_ignore_ascii_case(s);
    let lower = sql.to_ascii_lowercase();
    let mut prefix = "__pgviz_".to_owned();
    for i in 1.. {
        if !lower.contains(&prefix) {
            break;
        }
        prefix = format!("__pgviz{i}_");
    }
    let mut out = String::new();
    let mut edits = Vec::new();
    let mut cursor = 0;
    let mut i = 0;
    while i < tokens.len() {
        let start = i + 1;
        let mut end = start;
        let marker = format!("{prefix}{}", edits.len());
        let replacement = if is(i, "do") && is(start, "select") {
            if is(end + 1, "for") {
                end += 2;
                match word(end).to_ascii_lowercase().as_str() {
                    "update" | "share" => {}
                    "key" if is(end + 1, "share") => end += 1,
                    "no" if is(end + 1, "key") && is(end + 2, "update") => end += 2,
                    _ => return None,
                }
            }
            if !is(end + 1, "where") && !is(end + 1, "returning") {
                return None;
            }
            format!("UPDATE SET {marker}=0")
        } else {
            i += 1;
            continue;
        };
        let original = tokens[start].0.start..tokens[end].0.end;
        let replacement = "\n".repeat(sql[original.clone()].matches('\n').count()) + &replacement;
        out.push_str(&sql[cursor..original.start]);
        out.push_str(&replacement);
        cursor = original.end;
        edits.push(Edit {
            original,
            parsed_end: out.len(),
            marker,
            replacement,
        });
        i = end + 1;
    }
    if edits.is_empty() {
        return None;
    }
    out.push_str(&sql[cursor..]);
    Some((out, edits))
}

fn original_location(edits: &[Edit], location: usize) -> usize {
    let i = edits.partition_point(|e| e.parsed_end <= location);
    if i == 0 {
        return location;
    }
    edits[i - 1].original.end + (location - edits[i - 1].parsed_end)
}

fn infer_locations(infer: &mut Value, sql: &str, start: usize, end: usize) -> Option<()> {
    let Some(elems) = infer.get_mut("indexElems").and_then(Value::as_array_mut) else {
        return Some(());
    };
    let mut depth = 0usize;
    let mut elems = elems.iter_mut();
    let mut pending: Option<&mut Value> = None;
    for (r, _) in scan(sql.get(start..end)?)? {
        if let Some(elem) = pending.take()
            && elem["IndexElem"]["name"].is_string()
        {
            elem["IndexElem"]["location"] = (start + r.start).into();
        }
        match &sql[start + r.start..start + r.end] {
            "(" | "[" => {
                if depth == 0 {
                    pending = elems.next();
                }
                depth += 1;
            }
            ")" | "]" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    break;
                }
            }
            "," if depth == 1 => {
                pending = elems.next();
            }
            _ => {}
        }
    }
    Some(())
}

fn walk(v: &mut Value, f: &mut impl FnMut(&mut Value) -> Option<()>) -> Option<()> {
    if v.is_object() {
        f(v)?;
    }
    match v {
        Value::Array(values) => {
            for v in values {
                walk(v, f)?;
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                walk(v, f)?;
            }
        }
        _ => {}
    }
    Some(())
}

pub(in crate::analysis) fn returning_aliases(clause: &Value) -> Option<[Option<&str>; 2]> {
    let mut aliases = [None, None];
    for entry in super::super::list(&clause["options"]) {
        let option = &entry["ReturningOption"];
        let index = match option["option"].as_str()? {
            "RETURNING_OPTION_OLD" => 0,
            "RETURNING_OPTION_NEW" => 1,
            _ => return None,
        };
        if aliases[index].replace(option["value"].as_str()?).is_some() {
            return None;
        }
    }
    Some(aliases)
}

pub(super) fn validate_aliases(mut tree: Value, version: i32) -> Option<Value> {
    walk(&mut tree, &mut |node| {
        if let Some(clause) = node.get("returningClause")
            && clause.get("options").is_some()
        {
            if version != 0 && version < 180000 {
                return None;
            }
            returning_aliases(clause)?;
        }
        Some(())
    })?;
    Some(tree)
}

pub(super) fn sql(sql: &str, version: i32) -> Option<Value> {
    let (input, edits) = edits(sql, version)?;
    let mut tree = validate_aliases(sql_json(&input)?, version)?;
    let markers: HashMap<_, _> = edits.iter().map(|e| (e.marker.as_str(), e)).collect();
    let mut restored = HashSet::new();
    walk(&mut tree, &mut |n| {
        if let Some(loc) = n["location"].as_u64() {
            n["location"] = original_location(&edits, loc as usize).into();
        }
        if n["returningClause"]["exprs"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
            && let Some(c) = n.get_mut("onConflictClause")
            && let Some([target]) = c["targetList"].as_array().map(Vec::as_slice)
            && let Some(e) = target["ResTarget"]["name"]
                .as_str()
                .and_then(|id| markers.get(id))
            && c["infer"].is_object()
        {
            let start = original_location(
                &edits,
                c["infer"]["location"].as_u64().unwrap_or(0) as usize,
            );
            infer_locations(&mut c["infer"], sql, start, e.original.start)?;
            c["action"] = "ONCONFLICT_SELECT".into();
            c.as_object_mut()?.remove("targetList");
            restored.insert(e.marker.as_str());
        }
        Some(())
    })?;
    (restored.len() == edits.len()).then_some(tree)
}

pub(super) fn pl(def: &str, version: i32, error: &str) -> Option<Result<Value, pg_query::Error>> {
    let namespace =
        error == "Not implemented (LookupExplicitNamespace only supports pg_catalog and public)";
    if !namespace && version != 0 && version < 190000 {
        return None;
    }
    let mut decl = pg_query::parse(def, 0).ok()?.protobuf;
    let [stmt] = decl.stmts.as_mut_slice() else {
        return None;
    };
    let Node::CreateFunctionStmt(f) = stmt.stmt.as_mut()?.node.as_mut()? else {
        return None;
    };
    if namespace {
        // The standalone parser lacks the server's type catalog. Drop custom
        // schema qualifiers only in the signature used to parse the body.
        let args = f
            .parameters
            .iter_mut()
            .filter_map(|p| match p.node.as_mut()? {
                Node::FunctionParameter(arg) => arg.arg_type.as_mut(),
                _ => None,
            });
        for typ in args.chain(&mut f.return_type) {
            if let [schema, _] = typ.names.as_slice()
                && let Some(Node::String(s)) = &schema.node
                && !matches!(s.sval.as_str(), "pg_catalog" | "public")
            {
                typ.names.remove(0);
            }
        }
        let compat = pg_query::deparse(&decl, Default::default()).ok()?;
        return Some(super::parse_pl(&compat));
    }
    let opt = f.options.iter_mut().find_map(|o| match o.node.as_mut()? {
        Node::DefElem(d) if d.defname == "as" => Some(d),
        _ => None,
    })?;
    let Node::List(list) = opt.arg.as_mut()?.node.as_mut()? else {
        return None;
    };
    let [lit] = list.items.as_mut_slice() else {
        return None;
    };
    let Node::String(lit) = lit.node.as_mut()? else {
        return None;
    };
    let (input, edits) = edits(&lit.sval, version)?;
    let original = std::mem::replace(&mut lit.sval, input);
    let compat = pg_query::deparse(&decl, Default::default()).ok()?;
    let mut tree = match super::parse_pl(&compat) {
        Ok(v) => v,
        Err(err) => return Some(Err(err)),
    };
    walk(&mut tree, &mut |n| {
        if let Some(expr) = n.get_mut("PLpgSQL_expr")
            && let Some(query) = expr["query"].as_str()
        {
            let result = edits.iter().fold(query.to_owned(), |s, e| {
                s.replace(&e.replacement, &original[e.original.clone()])
            });
            expr["query"] = result.into();
        }
        Some(())
    })?;
    Some(Ok(tree))
}

#[cfg(test)]
mod tests {
    use super::super::Parser;

    #[test]
    fn decoder_limits_do_not_report_valid_nested_sql_as_rejected() {
        let sql = format!("SELECT {}1{}", "f(".repeat(96), ")".repeat(96));
        assert_ne!(Parser::for_test().sql_rejected(&sql), Some(true));
    }

    #[test]
    fn preserves_native_returning_clause_and_restores_conflict_action_and_locations() {
        let sql = r#"INSERT INTO t(id) VALUES(1) ON CONFLICT ( id /*,*/, "key" ) DO SELECT FOR NO KEY UPDATE WHERE excluded.a > t.a RETURNING WITH (OLD AS prev, NEW AS "After") prev.id, "After".a"#;
        let mut p = Parser::for_version(190000);
        let tree = p.sql(sql).unwrap();
        let stmt = &tree["stmts"][0]["stmt"]["InsertStmt"];
        let clause = &stmt["returningClause"];
        assert_eq!(clause["options"][0]["ReturningOption"]["value"], "prev");
        assert_eq!(clause["options"][1]["ReturningOption"]["value"], "After");
        let c = &stmt["onConflictClause"];
        assert_eq!(c["action"], "ONCONFLICT_SELECT");
        assert!(c["targetList"].is_null());
        assert_eq!(
            c["infer"]["indexElems"][1]["IndexElem"]["location"],
            sql.find("\"key\"").unwrap()
        );
        assert_eq!(
            c["whereClause"]["A_Expr"]["lexpr"]["ColumnRef"]["location"],
            sql.find("excluded.a").unwrap()
        );
        assert_eq!(
            clause["exprs"][1]["ResTarget"]["val"]["ColumnRef"]["location"],
            sql.rfind("\"After\"").unwrap()
        );
    }

    #[test]
    fn rejects_invalid_and_future_grammar() {
        for (ver, sql) in [
            (170000, "DELETE FROM t RETURNING WITH (OLD AS o) o.id"),
            (
                170000,
                "WITH gone AS (DELETE FROM t RETURNING WITH (OLD AS o) o.id) SELECT * FROM gone",
            ),
            (
                180000,
                "INSERT INTO t DEFAULT VALUES ON CONFLICT(id) DO SELECT RETURNING id",
            ),
            (
                190000,
                "INSERT INTO t DEFAULT VALUES ON CONFLICT DO SELECT RETURNING id",
            ),
            (
                190000,
                "INSERT INTO t DEFAULT VALUES ON CONFLICT(id) DO SELECT",
            ),
            (
                190000,
                "INSERT INTO t DEFAULT VALUES ON CONFLICT(id) DO SELECT FOR KEY UPDATE RETURNING id",
            ),
            (
                180000,
                "DELETE FROM t RETURNING WITH (OLD AS o, OLD AS b) b.id",
            ),
        ] {
            assert!(Parser::for_version(ver).sql(sql).is_none(), "{ver}: {sql}");
        }
    }

    #[test]
    fn trigger_datums_preserve_sql_literals() {
        let def = "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM ',{}},'; RETURN NEW; END $$";
        let tree = Parser::for_version(180000).pl(def).unwrap().unwrap();
        let body = &tree[0]["PLpgSQL_function"]["action"]["PLpgSQL_stmt_block"]["body"];
        assert_eq!(
            body[0]["PLpgSQL_stmt_perform"]["expr"]["PLpgSQL_expr"]["query"],
            "SELECT ',{}},'"
        );
    }

    #[test]
    fn normalized_pl_keeps_original_sql_source() {
        let sql = "UPDATE t SET x=0 RETURNING WITH (NEW AS now_row) now_row.x";
        let def = format!(
            "CREATE FUNCTION f() RETURNS SETOF integer LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY {sql}; END $$"
        );
        let tree = Parser::for_version(180000).pl(&def).unwrap().unwrap();
        let stmt = &tree[0]["PLpgSQL_function"]["action"]["PLpgSQL_stmt_block"]["body"][0]["PLpgSQL_stmt_return_query"];
        assert_eq!(stmt["query"]["PLpgSQL_expr"]["query"], sql);
    }
}
