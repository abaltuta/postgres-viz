use super::{
    Node, field,
    query::Labels,
    rows,
    selectors::{push_identifier, signature},
};
use crate::analysis::parser::Parser;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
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

impl Target {
    fn object_label(&self) -> String {
        let mut label = String::new();
        push_identifier(&mut label, &self.schema);
        label.push('.');
        push_identifier(&mut label, &self.name);
        if let Some(args) = &self.args {
            write!(label, "({})", args.join(", ")).unwrap();
        }
        label
    }

    fn matches(&self, raw: &str, parser: &mut Parser) -> Result<bool, String> {
        let Some(args) = &self.args else {
            return Ok(raw == self.name);
        };
        let (base, sig) = signature(raw);
        if base != self.name {
            return Ok(false);
        }
        // Let PostgreSQL interpret argument names and modes in the captured signature.
        let declaration = format!("CREATE FUNCTION f{sig} RETURNS void LANGUAGE sql AS 'SELECT 1'");
        let parsed = parser.sql(&declaration).ok_or_else(|| {
            parser
                .failure
                .unwrap_or("Could not parse captured function signature")
        })?;
        let f = &parsed["stmts"][0]["stmt"]["CreateFunctionStmt"];
        Ok(!f.is_null() && input_types(f).as_ref().ok() == Some(args))
    }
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

struct Step<'a> {
    edge: &'a Node<'a>,
    via: &'a str,
    possible: bool,
    blocker: bool,
}

impl Step<'_> {
    fn rank(&self) -> (bool, bool, bool, &str, &str) {
        (
            self.possible,
            !self.blocker,
            field(self.edge, "provenance") != "catalog",
            self.via,
            field(self.edge, "id"),
        )
    }
}

pub(super) struct Index<'a> {
    labels: Labels<'a, Node<'a>>,
    objects: HashMap<(&'a str, &'a str), Vec<(&'a str, &'a str)>>,
    columns: HashMap<&'a str, &'a Node<'a>>,
    members: HashMap<&'a str, Vec<&'a Node<'a>>>,
    incoming: HashMap<&'a str, Vec<&'a Node<'a>>>,
    fingerprint: String,
}

fn index<'a>(s: &'a Node<'a>, bytes: &[u8]) -> Index<'a> {
    let labels = Labels::new(s);
    let mut objects: HashMap<_, Vec<_>> = HashMap::new();
    for o in rows(s, "objects") {
        let key = (field(o, "schema"), field(o, "kind"));
        objects
            .entry(key)
            .or_default()
            .push((field(o, "name"), field(o, "id")));
    }
    let columns = rows(s, "columns")
        .iter()
        .map(|c| (field(c, "id"), c))
        .collect();
    let members = super::group_rows(rows(s, "columns"), "objectId");
    let incoming = super::group_rows(rows(s, "relationships"), "target");
    let mut fingerprint = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(fingerprint, "{byte:02x}").unwrap();
    }
    Index {
        labels,
        objects,
        columns,
        members,
        incoming,
        fingerprint,
    }
}

pub(super) fn analyze(reviewer: &super::Reviewer<'_>, sql: &str) -> Result<Value, String> {
    if sql.len() > super::MAX_MIGRATION_BYTES {
        return Err("Migration exceeds 1 MiB".into());
    }
    let s = &reviewer.query.snapshot;
    let mut parser = Parser::with_worker(0, reviewer.query.worker);
    let ast = parser
        .sql(sql)
        .ok_or_else(|| parser.failure.unwrap_or("Could not parse migration SQL"))?;
    let stmts = ast["stmts"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("Expected migration SQL")?;
    let Index {
        labels,
        objects,
        columns,
        members,
        incoming,
        fingerprint,
    } = reviewer
        .index
        .get_or_init(|| index(s, reviewer.query.bytes));
    let name = |id: &str| labels.endpoint(id, columns);
    let mut changes = Vec::new();
    let mut issues = Vec::new();
    let warnings = rows(&s["diagnostics"], "warnings").len();
    let unresolved = rows(&s["diagnostics"], "unresolved").len();
    if !super::diagnostics_known(s) {
        issues.push(json!({"message":super::UNKNOWN_DIAGNOSTICS}));
    } else if warnings + unresolved > 0 {
        issues.push(json!({"message":format!("Snapshot contains {warnings} warnings and {unresolved} unresolved references")}));
    }
    let mut actions = 0;
    let mut budget = 5000usize;
    for (i, stmt) in stmts.iter().enumerate() {
        let start = stmt["stmt_location"].as_u64().unwrap_or(0) as usize;
        let end = stmt["stmt_len"]
            .as_u64()
            .map_or(sql.len(), |len| start + len as usize);
        'actions: for (j, target) in targets(&stmt["stmt"]).into_iter().enumerate() {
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
            for &(raw, id) in objects.get(&key).into_iter().flatten() {
                if !t.matches(raw, &mut parser)? {
                    continue;
                }
                if candidate.is_some() {
                    issue(format!("Ambiguous {}: {}", t.kind, t.object_label()));
                    continue 'actions;
                }
                candidate = Some(id);
            }
            let Some(object) = candidate else {
                issue(format!("No matching {}: {}", t.kind, t.object_label()));
                continue;
            };
            let root = if let Some(col) = &t.column {
                let mut matches = members
                    .get(object)
                    .into_iter()
                    .flatten()
                    .filter(|&&c| field(c, "name") == col);
                let Some(&column) = matches.next() else {
                    let mut message = format!("Column not found: {}.", name(object));
                    push_identifier(&mut message, col);
                    issue(message);
                    continue;
                };
                if matches.next().is_some() {
                    issue(format!("Ambiguous column: {}", name(field(column, "id"))));
                    continue;
                }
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
            let mut frontier = vec![(root, false)];
            let mut depth = 0;
            while !frontier.is_empty() {
                depth += 1;
                let mut inputs = Vec::new();
                for (id, possible) in frontier.drain(..) {
                    inputs.push((id, id, possible));
                    // A relation-only edge cannot prove a particular column was read.
                    if id == root && root != object {
                        inputs.push((id, object, true));
                    }
                    if matches!(labels.kind(id), "view" | "matview" | "table") {
                        for &column in members.get(id).into_iter().flatten() {
                            let member = field(column, "id");
                            if seen.insert(member) {
                                inputs.push((id, member, possible || depth > 1));
                            }
                        }
                    }
                }
                // Settle a whole hop before propagating uncertainty to the next one.
                let mut next: BTreeMap<_, Step> = BTreeMap::new();
                for (id, input, indirect) in inputs {
                    for &edge in incoming.get(input).into_iter().flatten() {
                        let source = field(edge, "source");
                        if seen.contains(source) {
                            continue;
                        }
                        let k = labels.kind(source);
                        let rel = field(edge, "kind");
                        let uncertain = indirect || field(edge, "provenance") == "fallback";
                        let blocker = depth == 1
                            && !uncertain
                            && t.operation == "alter_column_type"
                            && field(edge, "provenance") == "catalog"
                            && (matches!(k, "function" | "procedure" | "view" | "matview")
                                || (k == "column" && rel == "default"));
                        let step = Step {
                            edge,
                            via: id,
                            possible: uncertain,
                            blocker,
                        };
                        if next
                            .get(source)
                            .is_none_or(|best| step.rank() < best.rank())
                        {
                            next.insert(source, step);
                            if next.len() > budget {
                                return Err("Review exceeds 5000 affected endpoints. Split the migration or narrow the snapshot.".into());
                            }
                        }
                    }
                }
                budget -= next.len();
                for (source, step) in next {
                    seen.insert(source);
                    let edge = step.edge;
                    let input = field(edge, "target");
                    let k = labels.kind(source);
                    let rel = field(edge, "kind");
                    let (effect, reason) = finding(k, rel, t.operation, step.blocker);
                    affected.push(json!({
                        "id":source, "name":name(source), "kind":k, "depth":depth,
                        "via":name(step.via), "viaId":step.via, "possible":step.possible,
                        "relationship":{
                            "id":field(edge,"id"), "kind":rel, "source":source,
                            "target":input, "targetName":name(input), "provenance":field(edge,"provenance")
                        },
                        "effect":effect, "reason":reason
                    }));
                    frontier.push((source, step.possible));
                }
            }
            change["affected"] = Value::Array(affected);
            changes.push(change);
        }
    }
    let mut report = json!({
        "version":1, "database":field(s,"database"), "snapshotSha256":fingerprint,
        "partial":!issues.is_empty(), "issues":issues,
        "scope":"Existing dependencies in the original snapshot only. SQL is not executed. Earlier statements, new dependencies and data changes are not simulated."
    });
    report["changes"] = Value::Array(changes);
    Ok(report)
}
