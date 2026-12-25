use super::{Node, field, query::Labels, rows, selectors::signature};
use crate::analysis::parser::Parser;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;

struct Target {
    operation: &'static str,
    schema: String,
    name: String,
    kind: &'static str,
    column: Option<String>,
    after: Option<String>,
    args: Option<Vec<String>>,
}
fn identifier(node: &Value) -> &str {
    field(&node["String"], "sval")
}
fn qualified(nodes: &[Value]) -> Result<(String, String), String> {
    match nodes {
        [s, n] => Ok((identifier(s).into(), identifier(n).into())),
        _ => Err("Use a schema-qualified name".into()),
    }
}
fn type_name(node: &Value, include_modifiers: bool) -> Result<String, String> {
    let raw = match rows(node, "names") {
        [n] => identifier(n),
        [s, n] if identifier(s) == "pg_catalog" => identifier(n),
        _ => return Err("Unsupported qualified type".into()),
    };
    let base = match raw {
        "int2" => "smallint",
        "int4" => "integer",
        "int8" => "bigint",
        "float4" => "real",
        "float8" => "double precision",
        "bool" => "boolean",
        "varchar" => "character varying",
        "bpchar" => "character",
        "timestamp" => "timestamp without time zone",
        "timestamptz" => "timestamp with time zone",
        "time" => "time without time zone",
        "timetz" => "time with time zone",
        "varbit" => "bit varying",
        "text" | "uuid" | "json" | "jsonb" | "date" | "numeric" | "bytea" | "interval" | "oid"
        | "bit" | "inet" | "cidr" | "xml" => raw,
        _ => return Err(format!("Unsupported type {raw}")),
    };
    let (base, suffix) = match base.split_once(' ') {
        Some((prefix @ ("timestamp" | "time"), _)) => base.split_at(prefix.len()),
        _ => (base, ""),
    };
    let mut ty = base.to_string();
    if include_modifiers && let Some(mods) = node["typmods"].as_array() {
        // PostgreSQL encodes interval field ranges as bit masks.
        if raw == "interval" {
            return Err("Unsupported interval field range or precision".into());
        }
        ty.push('(');
        for (i, modifier) in mods.iter().enumerate() {
            if i > 0 {
                ty.push(',');
            }
            let number = modifier["A_Const"]["ival"]
                .as_object()
                .ok_or("Unsupported type modifier")?;
            // PostgreSQL omits the inner integer field for zero.
            write!(
                ty,
                "{}",
                number.get("ival").and_then(Value::as_i64).unwrap_or(0)
            )
            .unwrap();
        }
        ty.push(')');
    }
    ty.push_str(suffix);
    if node.get("arrayBounds").is_some() {
        ty.push_str("[]");
    }
    Ok(ty)
}
fn input_types(node: &Value) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    for p in rows(node, "parameters") {
        let p = &p["FunctionParameter"];
        if !matches!(
            p["mode"].as_str(),
            Some("FUNC_PARAM_OUT" | "FUNC_PARAM_TABLE")
        ) {
            // PostgreSQL ignores type modifiers when identifying an overload.
            args.push(type_name(&p["argType"], false)?);
        }
    }
    Ok(args)
}
fn targets(stmt: &Value) -> Vec<Result<Target, String>> {
    let relation = |n: &Value| -> Result<(String, String), String> {
        if !n["catalogname"].is_null() {
            return Err("Cross-database names are unsupported".into());
        }
        Ok((
            n["schemaname"]
                .as_str()
                .ok_or("Use a schema-qualified name")?
                .into(),
            n["relname"].as_str().ok_or("Missing relation")?.into(),
        ))
    };
    let object = |operation, kind, (schema, name)| Target {
        operation,
        kind,
        schema,
        name,
        column: None,
        after: None,
        args: None,
    };
    if let Some(n) = stmt
        .get("AlterTableStmt")
        .filter(|n| n["objtype"] == "OBJECT_TABLE")
    {
        return rows(n, "cmds")
            .iter()
            .map(|item| {
                let cmd = &item["AlterTableCmd"];
                let (operation, after) = match cmd["subtype"].as_str() {
                    Some("AT_AlterColumnType") => (
                        "alter_column_type",
                        Some(type_name(&cmd["def"]["ColumnDef"]["typeName"], true)?),
                    ),
                    Some("AT_DropColumn") => ("drop_column", None),
                    _ => return Err(format!("Unsupported ALTER TABLE action {}", cmd["subtype"])),
                };
                Ok(Target {
                    column: Some(cmd["name"].as_str().ok_or("Missing column")?.into()),
                    after,
                    ..object(operation, "table", relation(&n["relation"])?)
                })
            })
            .collect();
    }
    if let Some(n) = stmt.get("DropStmt") {
        let (operation, kind) = match n["removeType"].as_str() {
            Some("OBJECT_TABLE") => ("drop_table", "table"),
            Some("OBJECT_VIEW") => ("drop_view", "view"),
            Some("OBJECT_MATVIEW") => ("drop_materialized_view", "matview"),
            _ => return vec![Err("Unsupported DROP object".into())],
        };
        return rows(n, "objects")
            .iter()
            .map(|item| {
                qualified(rows(&item["List"], "items")).map(|pair| object(operation, kind, pair))
            })
            .collect();
    }
    if let Some(n) = stmt.get("ViewStmt").filter(|n| n["replace"] == true) {
        return vec![relation(&n["view"]).map(|pair| object("replace_view", "view", pair))];
    }
    if let Some(n) = stmt
        .get("CreateFunctionStmt")
        .filter(|n| n["replace"] == true && n["is_procedure"] != true)
    {
        return vec![qualified(rows(n, "funcname")).and_then(|pair| {
            Ok(Target {
                args: Some(input_types(n)?),
                ..object("replace_function", "function", pair)
            })
        })];
    }
    vec![Err(format!(
        "Unsupported statement {}",
        stmt.as_object()
            .and_then(|o| o.keys().next())
            .map(String::as_str)
            .unwrap_or("unknown")
    ))]
}

fn finding(kind: &str, edge: &str, op: &str, blocker: bool) -> (&'static str, &'static str) {
    let (effect, reason) = match (kind, edge, op) {
        ("matview", _, _) => (
            "check_results",
            "Stored results may change on refresh. Check the defining query.",
        ),
        ("view", _, _) => (
            "check_results",
            "Check projected values, filters and result types.",
        ),
        ("index", _, "replace_function") => (
            "check_index",
            "Expression keys may be stale if function results change. Check whether a rebuild is needed.",
        ),
        ("index", _, _) => (
            "review_dependency",
            "Check index expressions, predicates and operator compatibility.",
        ),
        ("column", "default", _) => (
            "review_dependency",
            "Check generated or default expressions for type dependencies.",
        ),
        ("function" | "procedure", _, _) => (
            "review_dependency",
            "Check parameter types, overload resolution and return values.",
        ),
        ("constraint", _, _) | (_, "fk", _) => (
            "review_dependency",
            "Check key compatibility and constraint expressions.",
        ),
        _ => (
            "review_dependency",
            "Inspect this recorded dependency before migrating.",
        ),
    };
    (if blocker { "potential_blocker" } else { effect }, reason)
}

pub(super) fn analyze(
    s: &Node<'_>,
    worker: &std::path::Path,
    bytes: &[u8],
    sql: &str,
) -> Result<Value, String> {
    if sql.len() > super::MAX_MIGRATION_BYTES {
        return Err("Migration exceeds 1 MiB".into());
    }
    let mut parser = Parser::with_worker(0, worker);
    let ast = parser
        .sql(sql)
        .ok_or("Could not parse migration SQL or parser worker unavailable")?;
    let stmts = ast["stmts"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("Expected migration SQL")?;
    let labels = Labels::new(s);
    let mut objects: HashMap<_, Vec<_>> = HashMap::new();
    for o in rows(s, "objects") {
        let key = (field(o, "schema"), field(o, "kind"));
        objects.entry(key).or_default().push((field(o, "name"), o));
    }
    let columns = rows(s, "columns")
        .iter()
        .map(|c| (field(c, "id"), c))
        .collect();
    let mut members = super::group_rows(rows(s, "columns"), "objectId");
    let name = |id: &str| labels.endpoint(id, &columns);
    let mut incoming = super::group_rows(rows(s, "relationships"), "target");
    for edges in incoming.values_mut() {
        edges.sort_by_key(|e| (field(*e, "source"), field(*e, "id")));
    }
    for columns in members.values_mut() {
        columns.sort_unstable_by_key(|c| field(*c, "id"));
    }
    let mut changes = Vec::new();
    let mut issues = Vec::new();
    let warnings = rows(&s["diagnostics"], "warnings").len();
    let unresolved = rows(&s["diagnostics"], "unresolved").len();
    if warnings + unresolved > 0 {
        issues.push(json!({"message":format!("Snapshot contains {warnings} warnings and {unresolved} unresolved references")}));
    }
    let mut actions = 0;
    let mut budget = 5000usize;
    for (i, stmt) in stmts.iter().enumerate() {
        let start = stmt["stmt_location"].as_u64().unwrap_or(0) as usize;
        let end = stmt["stmt_len"]
            .as_u64()
            .map_or(sql.len(), |len| start + len as usize);
        for (j, target) in targets(&stmt["stmt"]).into_iter().enumerate() {
            actions += 1;
            if actions > 256 {
                return Err(
                    "Split the migration into smaller scripts (maximum 256 actions)".into(),
                );
            }
            let action = || json!({"statement":i+1,"action":j+1,"startByte":start,"endByte":end});
            let mut issue = |message: String| {
                let mut item = action();
                item["message"] = json!(message);
                issues.push(item);
            };
            let t = match target {
                Ok(t) => t,
                Err(e) => {
                    issue(e);
                    continue;
                }
            };
            let mut candidate = None;
            let key = (t.schema.as_str(), t.kind);
            for &(raw, o) in objects.get(&key).into_iter().flatten() {
                if let Some(args) = &t.args {
                    let (base, sig) = signature(raw);
                    if base != t.name {
                        continue;
                    }
                    // Parse catalog argument names and modes using the same PostgreSQL grammar.
                    let declaration =
                        format!("CREATE FUNCTION f{sig} RETURNS void LANGUAGE sql AS 'SELECT 1'");
                    let parsed = parser
                        .sql(&declaration)
                        .ok_or("Could not parse captured function signature")?;
                    let f = &parsed["stmts"][0]["stmt"]["CreateFunctionStmt"];
                    if f.is_null() || input_types(f).as_ref().ok() != Some(args) {
                        continue;
                    }
                } else if raw != t.name {
                    continue;
                }
                if candidate.replace(field(o, "id")).is_some() {
                    candidate = None;
                    break;
                }
            }
            let Some(object) = candidate else {
                issue(format!(
                    "No unique existing {} match for {}.{}{} in the snapshot",
                    t.kind,
                    t.schema,
                    t.name,
                    t.args
                        .as_ref()
                        .map(|a| format!("({})", a.join(", ")))
                        .unwrap_or_default()
                ));
                continue;
            };
            let root = if let Some(col) = &t.column {
                let Some(&column) = members
                    .get(object)
                    .into_iter()
                    .flatten()
                    .find(|&&c| field(c, "name") == col)
                else {
                    issue(format!("Column not found: {}.{col}", name(object)));
                    continue;
                };
                field(column, "id")
            } else {
                object
            };
            let mut change = action();
            change["operation"] = json!(t.operation);
            change["target"] = json!({"id":root,"name":name(root),"kind":labels.kind(root)});
            if let Some(c) = columns.get(root) {
                change["before"] = json!(field(*c, "type"));
            }
            change["after"] = json!(t.after);
            let mut affected = Vec::new();
            let mut seen = HashSet::from([root]);
            let mut queue = VecDeque::from([(root, 0usize, false)]);
            // A relation-only edge cannot prove a particular column was read.
            while let Some((id, d, possible)) = queue.pop_front() {
                let mut inputs = vec![(id, possible)];
                if id == root && root != object {
                    inputs.push((object, true));
                }
                if matches!(labels.kind(id), "view" | "matview" | "table") {
                    for &column in members.get(id).into_iter().flatten() {
                        let member = field(column, "id");
                        if seen.insert(member) {
                            inputs.push((member, possible || d > 0));
                        }
                    }
                }
                for (input, indirect) in inputs {
                    for &edge in incoming.get(input).into_iter().flatten() {
                        let source = field(edge, "source");
                        if !seen.insert(source) {
                            continue;
                        }
                        if budget == 0 {
                            return Err("Review exceeds 5000 affected endpoints. Split the migration or narrow the snapshot.".into());
                        }
                        budget -= 1;
                        let k = labels.kind(source);
                        let rel = field(edge, "kind");
                        let uncertain = indirect || field(edge, "provenance") == "fallback";
                        let blocker = d == 0
                            && !uncertain
                            && t.operation == "alter_column_type"
                            && field(edge, "provenance") == "catalog"
                            && (matches!(k, "function" | "procedure" | "view" | "matview")
                                || (k == "column" && rel == "default"));
                        let (effect, reason) = finding(k, rel, t.operation, blocker);
                        affected.push((d + 1, source, json!({
                            "id":source, "name":name(source), "kind":k, "depth":d+1,
                            "via":name(id), "viaId":id, "possible":uncertain,
                            "relationship":{
                                "id":field(edge,"id"), "kind":rel, "source":source,
                                "target":input, "targetName":name(input), "provenance":field(edge,"provenance")
                            },
                            "effect":effect, "reason":reason
                        })));
                        queue.push_back((source, d + 1, uncertain));
                    }
                }
            }
            affected.sort_unstable_by_key(|&(depth, id, _)| (depth, id));
            change["affected"] =
                Value::Array(affected.into_iter().map(|(_, _, row)| row).collect());
            changes.push(change);
        }
    }
    let mut fingerprint = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(fingerprint, "{byte:02x}").unwrap();
    }
    let mut report = json!({
        "version":1, "database":field(s,"database"), "snapshotSha256":fingerprint,
        "partial":!issues.is_empty(), "issues":issues,
        "scope":"Existing dependencies in the original snapshot only. SQL is not executed. Earlier statements, new dependencies and data changes are not simulated."
    });
    report["changes"] = Value::Array(changes);
    Ok(report)
}
