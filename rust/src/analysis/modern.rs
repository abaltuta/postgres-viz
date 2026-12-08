use super::sql_json;
use pg_query::protobuf::{Token, node::Node};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

struct Edit {
    original: Range<usize>,
    parsed_end: usize,
    marker: String,
    replacement: String,
    aliases: Option<Value>,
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
    if version != 0 && version < 180000 {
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
        let (replacement, aliases) =
            if is(i, "returning") && is(start, "with") && is(start + 1, "(") {
                let mut aliases = json!({});
                let mut j = start + 2;
                loop {
                    let role = word(j).to_ascii_lowercase();
                    if !matches!(role.as_str(), "old" | "new")
                        || !aliases[&role].is_null()
                        || !is(j + 1, "as")
                    {
                        return None;
                    }
                    j += 2;
                    let (alias, token) = tokens.get(j)?;
                    if *token == Token::Uident && is(j + 1, "uescape") {
                        j += 2;
                    }
                    let sql = &sql[alias.start..tokens.get(j)?.0.end];
                    // Let the grammar fold, truncate and decode Unicode identifiers.
                    let from = sql_json(&format!("SELECT 1 FROM {sql}"))?;
                    let [rv] = from["stmts"][0]["stmt"]["SelectStmt"]["fromClause"]
                        .as_array()?
                        .as_slice()
                    else {
                        return None;
                    };
                    aliases[role] = rv["RangeVar"]["relname"].as_str()?.into();
                    j += 1;
                    if is(j, ")") {
                        end = j;
                        break;
                    }
                    if !is(j, ",") {
                        return None;
                    }
                    j += 1;
                }
                (format!("{marker},"), Some(aliases))
            } else if (version == 0 || version >= 190000) && is(i, "do") && is(start, "select") {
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
                (format!("UPDATE SET {marker}=0"), None)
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
            aliases,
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
    let mut idx = 0;
    let mut next = false;
    for (r, _) in scan(sql.get(start..end)?)? {
        if next {
            if let Some(elem) = elems.get_mut(idx)
                && elem["IndexElem"]["name"].is_string()
            {
                elem["IndexElem"]["location"] = (start + r.start).into();
            }
            next = false;
        }
        match &sql[start + r.start..start + r.end] {
            "(" | "[" => {
                if depth == 0 {
                    next = true;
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
                idx += 1;
                next = true;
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

pub(super) fn sql(sql: &str, version: i32) -> Option<Value> {
    let (input, edits) = edits(sql, version)?;
    let mut tree = sql_json(&input)?;
    let markers: HashMap<_, _> = edits.iter().map(|e| (e.marker.as_str(), e)).collect();
    let mut restored = HashSet::new();
    walk(&mut tree, &mut |n| {
        if let Some(loc) = n["location"].as_u64() {
            n["location"] = original_location(&edits, loc as usize).into();
        }
        if let Some(list) = n.get_mut("returningList").and_then(Value::as_array_mut)
            && list.len() > 1
        {
            let fields = &list[0]["ResTarget"]["val"]["ColumnRef"]["fields"];
            if let Some([field]) = fields.as_array().map(Vec::as_slice)
                && let Some(e) = field["String"]["sval"]
                    .as_str()
                    .and_then(|id| markers.get(id))
                && let Some(aliases) = &e.aliases
            {
                list.remove(0);
                n["returningAliases"] = aliases.clone();
                restored.insert(e.marker.as_str());
            }
        }
        if n["returningList"].as_array().is_some_and(|v| !v.is_empty())
            && let Some(c) = n.get_mut("onConflictClause")
            && let Some([target]) = c["targetList"].as_array().map(Vec::as_slice)
            && let Some(e) = target["ResTarget"]["name"]
                .as_str()
                .and_then(|id| markers.get(id))
            && e.aliases.is_none()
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

pub(super) fn pl(def: &str, version: i32) -> Option<Result<Value, pg_query::Error>> {
    if version != 0 && version < 180000 {
        return None;
    }
    let mut decl = pg_query::parse(def).ok()?.protobuf;
    let [stmt] = decl.stmts.as_mut_slice() else {
        return None;
    };
    let Node::CreateFunctionStmt(f) = stmt.stmt.as_mut()?.node.as_mut()? else {
        return None;
    };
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
    let compat = pg_query::deparse(&decl).ok()?;
    let mut tree = match pg_query::parse_plpgsql(&compat) {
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
    use serde_json::json;

    #[test]
    fn decoder_limits_do_not_report_valid_nested_sql_as_rejected() {
        let sql = format!("SELECT {}1{}", "f(".repeat(96), ")".repeat(96));
        assert_ne!(Parser::new().sql_rejected(&sql), Some(true));
    }

    #[test]
    fn normalizes_returning_aliases_conflict_action_and_locations() {
        let sql = r#"INSERT INTO t(id) VALUES(1) ON CONFLICT ( id /*,*/, "key" ) DO SELECT FOR NO KEY UPDATE WHERE excluded.a > t.a RETURNING WITH (OLD AS prev, NEW AS "After") prev.id, "After".a"#;
        let mut p = Parser::for_version(190000);
        let tree = p.sql(sql).unwrap();
        let stmt = &tree["stmts"][0]["stmt"]["InsertStmt"];
        assert_eq!(
            stmt["returningAliases"],
            json!({"old":"prev","new":"After"})
        );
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
            stmt["returningList"][1]["ResTarget"]["val"]["ColumnRef"]["location"],
            sql.rfind("\"After\"").unwrap()
        );
    }

    #[test]
    fn rejects_invalid_and_future_grammar() {
        for (ver, sql) in [
            (170000, "DELETE FROM t RETURNING WITH (OLD AS o) o.id"),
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
    fn normalized_pl_keeps_original_sql_source() {
        let sql = "UPDATE t SET x=0 RETURNING WITH (NEW AS now_row) now_row.x";
        let def = format!(
            "CREATE FUNCTION f() RETURNS SETOF integer LANGUAGE plpgsql AS $$ BEGIN RETURN QUERY {sql}; END $$"
        );
        let tree = Parser::for_version(180000).pl_error(&def).unwrap();
        let stmt = &tree[0]["PLpgSQL_function"]["action"]["PLpgSQL_stmt_block"]["body"][0]["PLpgSQL_stmt_return_query"];
        assert_eq!(stmt["query"]["PLpgSQL_expr"]["query"], sql);
    }
}
