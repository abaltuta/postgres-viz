use super::{Mode, Resolver, Scope, field, list, names, oid};
use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

struct Parameter<'a> {
    name: &'a str,
    mode: &'a str,
    defaulted: bool,
}

fn parameters(r: &Value) -> Vec<Parameter<'_>> {
    let inputs = r["inputCount"].as_u64().unwrap_or_default();
    let defaults = r["defaultCount"].as_u64().unwrap_or_default();
    let modes = list(&r["argModes"]);
    let mut seen_inputs = 0;
    (0..modes.len().max(inputs as usize))
        .filter_map(|i| {
            let mode = modes.get(i).and_then(Value::as_str).unwrap_or("i");
            let input = !matches!(mode, "o" | "t");
            if input {
                seen_inputs += 1;
            } else if r["kind"] != "p" {
                return None;
            }
            Some(Parameter {
                name: list(&r["argNames"])
                    .get(i)
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                mode,
                defaulted: input && seen_inputs > inputs.saturating_sub(defaults),
            })
        })
        .collect()
}

fn map_args(params: &[Parameter], f: &Value) -> Option<Vec<usize>> {
    let args = list(&f["args"]);
    let expand = params.last().is_some_and(|p| p.mode == "v") && f["func_variadic"] != true;
    if args.len() > params.len() && !expand {
        return None;
    }
    let mut supplied = vec![false; params.len()];
    let mut named = false;
    let mut mapped = Vec::with_capacity(args.len());
    for (i, arg) in args.iter().enumerate() {
        let name = field(&arg["NamedArgExpr"], "name");
        let slot = if name.is_empty() {
            if named {
                return None;
            }
            i.min(params.len().checked_sub(1)?)
        } else {
            if expand {
                return None;
            }
            named = true;
            let slot = params.iter().position(|p| p.name == name)?;
            if supplied[slot] || (params[slot].mode == "v" && i + 1 != args.len()) {
                return None;
            }
            slot
        };
        supplied[slot] = true;
        mapped.push(slot);
    }
    params
        .iter()
        .zip(supplied)
        .all(|(p, used)| used || p.defaulted)
        .then_some(mapped)
}

pub(super) fn slots(r: &Value, f: &Value) -> Option<Vec<(usize, String)>> {
    let params = parameters(r);
    Some(
        map_args(&params, f)?
            .into_iter()
            .map(|i| (i, params[i].mode.to_owned()))
            .collect(),
    )
}

struct Routine<'a> {
    row: &'a Value,
    hidden: bool,
    params: Vec<Parameter<'a>>,
}
#[derive(Default)]
pub(in crate::analysis) struct Catalog<'a> {
    routines: HashMap<&'a str, Vec<Routine<'a>>>,
    pub(super) builtins: HashSet<(&'a str, &'a str)>,
    pub(super) view_functions: HashMap<(&'a str, &'a str), Vec<&'a Value>>,
    types: HashMap<&'a str, Vec<NamedType<'a>>>,
    flags: HashMap<&'a str, TypeFlags>,
    pub(super) shapes: HashMap<&'a str, &'a Value>,
    pub(in crate::analysis) relation_types: HashMap<&'a str, &'a str>,
    casts: HashMap<(&'a str, &'a str), &'a str>,
    ancestors: HashSet<(&'a str, &'a str)>,
    implicit: HashSet<(&'a str, &'a str)>,
    pub(in crate::analysis) has_overloads: bool,
}

struct NamedType<'a> {
    schema: &'a str,
    oid: &'a str,
    visible: bool,
}

struct TypeFlags {
    string_type: bool,
    cast_target: bool,
}

impl<'a> Catalog<'a> {
    pub(in crate::analysis) fn new(c: &'a Capture) -> Self {
        let mut result = Self::default();
        for (category, row) in &c.metadata {
            match category.as_str() {
                "scalar_builtin_function" | "pinned_set_function" | "set_returning_operator" => {
                    if let Some(name) = row.as_str() {
                        result.builtins.insert((category, name));
                    }
                }
                "scalar_range_shadow" | "series_overload_view" => {
                    result
                        .view_functions
                        .entry((category, field(row, "id")))
                        .or_default()
                        .push(row);
                }
                "type_shape" => {
                    let oid = field(row, "oid");
                    result.shapes.insert(oid, row);
                    if let Some(rel) = row["relation"].as_str() {
                        result.relation_types.insert(rel, oid);
                    }
                }
                "inherited_row_type" => {
                    result
                        .ancestors
                        .insert((field(row, "child"), field(row, "parent")));
                }
                "implicit_row_cast" => {
                    result
                        .implicit
                        .insert((field(row, "source"), field(row, "target")));
                }
                "explicit_cast" => {
                    result.casts.insert(
                        (field(row, "source"), field(row, "target")),
                        field(row, "method"),
                    );
                }
                "routine" | "catalog_overload" => {
                    let hidden = category == "catalog_overload";
                    result.has_overloads |= hidden;
                    result
                        .routines
                        .entry(field(row, "name"))
                        .or_default()
                        .push(Routine {
                            row,
                            hidden,
                            params: parameters(row),
                        });
                }
                "call_type" => {
                    let oid = field(row, "oid");
                    result.flags.insert(
                        oid,
                        TypeFlags {
                            string_type: row["stringType"] == true,
                            cast_target: row["castTarget"] == true,
                        },
                    );
                    result
                        .types
                        .entry(field(row, "name"))
                        .or_default()
                        .push(NamedType {
                            schema: field(row, "schema"),
                            oid,
                            visible: row["visible"] == true,
                        });
                }
                _ => {}
            }
        }
        // Keep hidden overloads in capture order after the sorted visible routines.
        for group in result.routines.values_mut() {
            group.sort_by_key(|r| (r.hidden, if r.hidden { "" } else { field(r.row, "id") }));
        }
        result
    }

    pub(in crate::analysis) fn routines_named(
        &self,
        name: &str,
    ) -> impl Iterator<Item = (bool, &'a Value)> {
        self.routines
            .get(name)
            .into_iter()
            .flatten()
            .map(|r| (r.hidden, r.row))
    }

    pub(super) fn base<'b>(&'b self, mut oid: &'b str) -> &'b str {
        while let Some(next) = self
            .shapes
            .get(oid)
            .and_then(|s| s["base"].as_str())
            .filter(|s| !s.is_empty())
        {
            oid = next;
        }
        oid
    }
}

struct Lookup<'a, 'c> {
    calls: &'a Catalog<'c>,
    capture: &'a Capture,
    owner: &'a Value,
    mode: Mode,
    existing: Option<(&'a HashSet<&'c str>, &'a HashSet<String>)>,
}

impl<'a, 'c> From<&'a Resolver<'_, 'c>> for Lookup<'a, 'c> {
    fn from(a: &'a Resolver<'_, 'c>) -> Self {
        Self {
            calls: a.calls,
            capture: a.catalog.capture,
            owner: a.owner,
            mode: a.mode,
            existing: Some((&a.indexes.existing, a.existing)),
        }
    }
}

fn visible<'a>(
    a: &Lookup<'_, '_>,
    mut rows: Vec<&'a Routine<'a>>,
    parts: &[&str],
) -> Vec<&'a Routine<'a>> {
    if parts.len() >= 2 {
        rows.retain(|r| r.row["schema"] == parts[parts.len() - 2]);
    }
    if a.mode != Mode::Routine {
        rows.retain(|r| {
            (r.hidden
                || a.existing.is_some_and(|(snapshot, added)| {
                    let id = format!("calls|{}|{}", field(a.owner, "id"), field(r.row, "id"));
                    snapshot.contains(id.as_str()) || added.contains(&id)
                }))
                && (parts.len() > 1 || r.row["visible"] == true)
        });
        return rows;
    }
    if parts.len() != 1 || rows.is_empty() {
        return rows;
    }
    let Some(schemas) = super::search_path(a.owner) else {
        return rows;
    };
    let filters = &a.capture.snapshot["schemas"];
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for schema in schemas {
        if schema == "pg_temp" {
            continue;
        }
        if schema == "$user" {
            return Vec::new();
        }
        if !a.calls.has_overloads && schema != "pg_catalog" {
            let filtered = if let Some(include) = filters["include"].as_array() {
                !include.iter().any(|v| v == schema)
            } else {
                list(&filters["exclude"]).iter().any(|v| v == schema)
                    || schema.starts_with("pg_")
                    || schema == "information_schema"
            };
            if filtered {
                return Vec::new();
            }
        }
        for r in rows.iter().filter(|r| r.row["schema"] == schema) {
            if let Some(sig) = r.row["inputTypes"].as_str()
                && !seen.insert(sig)
            {
                continue;
            }
            if !selected
                .iter()
                .any(|s: &&Routine| s.row["id"] == r.row["id"])
            {
                selected.push(*r);
            }
        }
    }
    selected
}

fn named_type<'a>(a: &Lookup<'a, '_>, parts: &[&str], function: bool) -> Option<&'a str> {
    let mut parts = parts;
    if function && parts.len() == 3 && a.capture.snapshot["database"] == parts[0] {
        parts = &parts[1..];
    }
    let group = a.calls.types.get(*parts.last()?)?;
    let by_schema = |s: &str| group.iter().find(|r| r.schema == s).map(|r| r.oid);
    match parts {
        [schema, _] => by_schema(schema),
        [_] if a.mode != Mode::Routine => Some(group.iter().find(|r| r.visible)?.oid),
        [_] => {
            if let Some(schemas) = super::search_path(a.owner) {
                for schema in schemas {
                    if schema == "$user" || (!function && schema == "pg_temp") {
                        break;
                    }
                    if schema != "pg_temp"
                        && let Some(oid) = by_schema(schema)
                    {
                        return Some(oid);
                    }
                }
                None
            } else if group.len() == 1 {
                by_schema("pg_catalog")
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn raw_type<'a>(a: &'a Resolver, arg: &Value) -> Option<&'a str> {
    raw(&a.into(), arg)
}

fn raw<'a>(a: &Lookup<'a, '_>, arg: &Value) -> Option<&'a str> {
    if let Some(cast) = arg.get("TypeCast") {
        let typ = &cast["typeName"];
        let oid = named_type(a, &names(&typ["names"]), false)?;
        return if list(&typ["arrayBounds"]).is_empty() {
            Some(oid)
        } else {
            a.calls.shapes.get(oid)?["array"].as_str()
        };
    }
    let literal = &arg["A_Const"];
    if literal.get("ival").is_some() {
        Some(oid::INT4)
    } else if literal.get("boolval").is_some() {
        Some(oid::BOOL)
    } else {
        literal["fval"]["fval"].as_str().map(|n| {
            if n.parse::<i64>().is_ok() {
                oid::INT8
            } else {
                oid::NUMERIC
            }
        })
    }
}

fn routine_candidates<'a>(
    a: &Lookup<'a, '_>,
    f: &Value,
    parts: &[&str],
    procedure: bool,
) -> Vec<&'a Routine<'a>> {
    let Some(group) = parts.last().and_then(|name| a.calls.routines.get(*name)) else {
        return Vec::new();
    };
    let accepted = group
        .iter()
        .filter(|r| (r.row["kind"] == "p") == procedure && map_args(&r.params, f).is_some())
        .collect();
    let rows = visible(a, accepted, parts);
    if procedure
        || rows.len() < 2
        || (a.mode == Mode::Routine && parts.len() == 1 && a.owner["searchPath"].is_null())
    {
        return rows;
    }
    let args = list(&f["args"]);
    let Some(types) = args
        .iter()
        .map(|arg| raw(a, arg))
        .collect::<Option<Vec<_>>>()
    else {
        return rows;
    };
    if rows.iter().any(|r| {
        r.params.len() != args.len()
            || r.params.last().is_some_and(|p| p.mode == "v")
            || !r.row["inputTypes"].is_string()
    }) {
        return rows;
    }
    let signature = types.join(" ");
    let exact: Vec<_> = rows
        .iter()
        .copied()
        .filter(|r| r.row["inputTypes"] == signature)
        .collect();
    if exact.is_empty() { rows } else { exact }
}

fn plain(f: &Value) -> Option<&Value> {
    let [arg] = list(&f["args"]) else {
        return None;
    };
    (arg.get("NamedArgExpr").is_none()
        && ["over", "agg_order", "agg_filter"]
            .iter()
            .all(|k| f[*k].is_null())
        && [
            "agg_star",
            "agg_distinct",
            "agg_within_group",
            "func_variadic",
        ]
        .iter()
        .all(|k| f[*k] != true))
    .then_some(arg)
}

fn expanded(r: &Routine) -> bool {
    matches!(&r.params[..],[p] if p.mode=="v")
}
fn input<'a>(r: &'a Routine) -> Option<&'a str> {
    if expanded(r) {
        r.row["variadicType"].as_str()
    } else {
        r.row["inputTypes"].as_str()?.split_whitespace().next()
    }
}

// Function notation can denote a type coercion. Exact user routines take precedence.
fn type_or_exact<'a>(
    a: &Lookup<'a, '_>,
    f: &Value,
    parts: &[&str],
    arg: &Value,
    arg_type: Option<&str>,
) -> Option<Vec<&'a Routine<'a>>> {
    let target = named_type(a, parts, true)?;
    if !a.calls.flags.get(target)?.cast_target {
        return None;
    }
    let Some(oid) = arg_type.or_else(|| raw(a, arg)) else {
        let literal = &arg["A_Const"];
        return (literal.get("sval").is_some() || literal["isnull"] == true).then(Vec::new);
    };
    let mut exact: Vec<_> = routine_candidates(a, f, parts, false)
        .into_iter()
        .filter(|r| input(r) == Some(oid))
        .collect();
    if let Some(first) = exact.first().copied() {
        if parts.len() == 1 && a.mode == Mode::Routine && !a.owner["searchPath"].is_null() {
            exact.retain(|r| r.row["schema"] == first.row["schema"]);
        }
        let ordinary: HashSet<_> = exact
            .iter()
            .filter(|r| !expanded(r))
            .map(|r| field(r.row, "schema"))
            .collect();
        exact.retain(|r| !expanded(r) || !ordinary.contains(field(r.row, "schema")));
        return Some(exact);
    }
    let source = a.calls.base(oid);
    let base = a.calls.base(target);
    if source == base {
        return Some(vec![]);
    }
    let string_type = |id: &str| a.calls.flags.get(id).is_some_and(|t| t.string_type);
    match a.calls.casts.get(&(source, base)).copied() {
        Some("b") => return Some(vec![]),
        Some("f") => return None,
        None if !string_type(source) && !string_type(base) => return None,
        _ => (),
    }
    let composite = oid == oid::RECORD
        || a.calls
            .shapes
            .get(source)
            .is_some_and(|t| t["composite"] == true);
    (!(string_type(target) && composite)).then(Vec::new)
}

fn composite<'a>(a: &Lookup<'a, '_>, parts: &[&str], oid: &str) -> Vec<&'a Routine<'a>> {
    if oid.is_empty() {
        return Vec::new();
    }
    let Some(group) = parts.last().and_then(|name| a.calls.routines.get(*name)) else {
        return Vec::new();
    };
    let base = a.calls.base(oid);
    let unary = json!({"args":[{}]});
    let admitted = group
        .iter()
        .filter(|r| {
            if r.row["kind"] == "p" || map_args(&r.params, &unary).is_none() {
                return false;
            }
            let Some(typ) = input(r) else {
                return false;
            };
            let shape = a.calls.shapes.get(a.calls.base(typ));
            typ == oid
                || typ == base
                || matches!(
                    typ,
                    oid::RECORD
                        | oid::ANY
                        | oid::ANYELEMENT
                        | oid::ANYNONARRAY
                        | oid::ANYCOMPATIBLE
                        | oid::ANYCOMPATIBLENONARRAY
                )
                || (oid == oid::RECORD
                    && shape.is_some_and(|s| {
                        s["composite"] == true
                            || s["relation"].as_str().is_some_and(|r| !r.is_empty())
                    }))
                || a.calls.ancestors.contains(&(base, typ))
                || a.calls.implicit.contains(&(base, a.calls.base(typ)))
        })
        .collect();
    let mut matched: HashMap<&str, Vec<&Routine>> = HashMap::new();
    for r in visible(a, admitted, parts) {
        let group = matched.entry(input(r).unwrap()).or_default();
        let schema = &r.row["schema"];
        if let Some(first) = group.first()
            && parts.len() == 1
            && a.mode == Mode::Routine
            && !a.owner["searchPath"].is_null()
            && first.row["schema"] != *schema
        {
            continue;
        }
        if expanded(r)
            && group
                .iter()
                .any(|old| old.row["schema"] == *schema && !expanded(old))
        {
            continue;
        }
        if !expanded(r) {
            group.retain(|old| old.row["schema"] != *schema || !expanded(old));
        }
        group.push(r);
    }
    if let Some(rows) = matched.remove(oid).or_else(|| matched.remove(base)) {
        return rows;
    }
    let mut rows: Vec<_> = matched.into_values().flatten().collect();
    rows.sort_by_key(|r| field(r.row, "id"));
    rows
}

fn candidates<'a>(
    a: &'a Resolver,
    f: &Value,
    s: Option<&Scope>,
    procedure: bool,
) -> Vec<&'a Routine<'a>> {
    let oid = if !procedure {
        plain(f).and_then(|arg| s.and_then(|scope| expression_type(a, arg, scope)))
    } else {
        None
    };
    typed_candidates(&a.into(), f, oid.as_deref(), procedure)
}

fn typed_candidates<'a>(
    a: &Lookup<'a, '_>,
    f: &Value,
    oid: Option<&str>,
    procedure: bool,
) -> Vec<&'a Routine<'a>> {
    let parts = names(&f["funcname"]);
    if !procedure && let Some(arg) = plain(f) {
        if let Some(rows) = type_or_exact(a, f, &parts, arg, oid) {
            return rows;
        }
        if let Some(oid) = oid.filter(|t| {
            *t == oid::RECORD
                || a.calls
                    .shapes
                    .get(a.calls.base(t))
                    .is_some_and(|s| s["composite"] == true || !s["relation"].is_null())
        }) {
            let rows = composite(a, &parts, oid);
            if !rows.is_empty() {
                return rows;
            }
        }
    }
    routine_candidates(a, f, &parts, procedure)
}

pub(super) fn whole_row_source<'s>(arg: &Value, scope: &'s Scope) -> Option<&'s super::RowSource> {
    let parts = names(&arg["ColumnRef"]["fields"]);
    let (schema, name) = match parts.as_slice() {
        [table] if scope.column(&parts).is_none() => ("", *table),
        [table, "*"] => ("", *table),
        [schema, table, "*"] => (*schema, *table),
        _ => return None,
    };
    for level in scope.levels.iter().rev() {
        let mut found = level
            .iter()
            .filter(|r| r.name == name && (schema.is_empty() || r.schema == schema));
        if let Some(row_source) = found.next() {
            return found.next().is_none().then_some(row_source);
        }
    }
    None
}

pub(super) fn parameter_index(owner: &Value, name: &str) -> Option<usize> {
    if let Some(number) = name.strip_prefix('$').and_then(|v| v.parse::<usize>().ok()) {
        let positional = number.checked_sub(1)?;
        let modes = list(&owner["argModes"]);
        if modes.is_empty() || owner["language"] != "sql" {
            return Some(positional);
        }
        return modes
            .iter()
            .enumerate()
            .filter(|(_, m)| !matches!(m.as_str(), Some("o" | "t")))
            .nth(positional)
            .map(|(i, _)| i);
    }
    list(&owner["argNames"]).iter().position(|v| v == name)
}

pub(super) fn parameter_relation<'a>(a: &'a Resolver, i: usize) -> Option<&'a str> {
    let oid = list(&a.owner["argTypes"]).get(i).and_then(Value::as_str);
    oid.and_then(|oid| a.calls.shapes.get(a.calls.base(oid)))
        .and_then(|shape| shape["relation"].as_str())
        .or_else(|| {
            list(&a.owner["argRelations"])
                .get(i)
                .and_then(Value::as_str)
        })
}

fn parameter_type<'a>(a: &'a Resolver, arg: &Value) -> Option<&'a str> {
    let parts = names(&arg["ColumnRef"]["fields"]);
    if let Some(pl) = &a.pl
        && let Some(name) = parts.first()
        && let Some([relation]) = pl.variables.get(*name).map(Vec::as_slice)
    {
        return match parts.as_slice() {
            [_] => a.calls.relation_types.get(relation.as_str()).copied(),
            [_, field] => a
                .catalog
                .resolved_columns(relation)?
                .iter()
                .find(|column| column.name == *field)
                .map(|column| column.shape.oid.as_str())
                .filter(|oid| !oid.is_empty()),
            _ => None,
        };
    }
    let name = if let Some(n) = arg["ParamRef"]["number"].as_u64() {
        format!("${n}")
    } else {
        match parts.as_slice() {
            [name] => name.to_string(),
            [label, name] if *label == field(a.owner, "name") => name.to_string(),
            _ => return None,
        }
    };
    list(&a.owner["argTypes"])
        .get(parameter_index(a.owner, &name)?)?
        .as_str()
}

pub(super) fn expression_type(a: &Resolver, arg: &Value, scope: &Scope) -> Option<String> {
    if arg.get("A_Indirection").is_some() || arg.get("SubLink").is_some() {
        return super::composite::expression_type(a, arg, scope);
    }
    if ["CoalesceExpr", "MinMaxExpr", "CaseExpr", "A_ArrayExpr"]
        .iter()
        .any(|tag| arg.get(*tag).is_some())
        || arg["A_Expr"]["kind"] == "AEXPR_NULLIF"
    {
        let oid = super::composite::shape(a, arg, scope).oid;
        return (!oid.is_empty()).then_some(oid);
    }
    if let Some(oid) = raw_type(a, arg) {
        return Some(oid.into());
    }
    if let Some(row_source) = whole_row_source(arg, scope) {
        return Some(row_source.row_type.clone()).filter(|t| !t.is_empty());
    }
    if let Some(super::ColumnMatch::Known(column)) =
        scope.column(&names(&arg["ColumnRef"]["fields"]))
        && let [id] = column.source_ids.as_slice()
    {
        return a.indexes.columns_by_id.get(id.as_str())?["typeOID"]
            .as_str()
            .map(str::to_owned);
    }
    if let Some(oid) = parameter_type(a, arg) {
        return Some(oid.into());
    }
    if let Some(f) = arg.get("FuncCall") {
        let args = candidates(a, f, Some(scope), false);
        let [r] = args.as_slice() else {
            return None;
        };
        if r.hidden {
            return None;
        }
        let result = field(r.row, "returnType");
        if result == oid::ANYELEMENT {
            let formals: Vec<_> = r.row["inputTypes"].as_str()?.split_whitespace().collect();
            let args = list(&f["args"]);
            if formals.len() != args.len() || expanded(r) {
                return None;
            }
            let slots = map_args(&r.params, f)?;
            let mut element = None;
            for (arg, slot) in args.iter().zip(slots) {
                match *formals.get(slot)? {
                    oid::ANYELEMENT => {
                        let oid = expression_type(
                            a,
                            arg.pointer("/NamedArgExpr/arg").unwrap_or(arg),
                            scope,
                        )?;
                        if oid == oid::ANYELEMENT
                            || element.as_ref().is_some_and(|prev| prev != &oid)
                        {
                            return None;
                        }
                        element = Some(oid);
                    }
                    oid::ANYARRAY
                    | oid::ANYNONARRAY
                    | oid::ANYENUM
                    | oid::ANYRANGE
                    | oid::ANYMULTIRANGE => return None,
                    _ => (),
                }
            }
            return element;
        }
        return (!result.is_empty()).then(|| result.to_owned());
    }
    if arg.get("RowExpr").is_some() {
        return Some(oid::RECORD.into());
    }
    if let Some(collate) = arg.get("CollateClause") {
        return expression_type(a, &collate["arg"], scope);
    }
    None
}

pub(super) fn function_kind(a: &Resolver, f: &Value, s: Option<&Scope>) -> Option<(bool, bool)> {
    let rows = candidates(a, f, s, false);
    if rows.is_empty() {
        return None;
    }
    let flags = |r: &&Routine| (r.row["aggregate"] == true, r.row["setReturning"] == true);
    let first = flags(&rows[0]);
    rows.iter().all(|r| flags(r) == first).then_some(first)
}
pub(super) fn resolve(
    a: &mut Resolver,
    f: &Value,
    s: Option<&Scope>,
    procedure: bool,
) -> Option<()> {
    let rows = candidates(a, f, s, procedure);
    let ids = exported_ids(&rows);
    let parts = names(&f["funcname"]);
    record(a, &ids, &parts, f, &parts, true)
}

fn exported_ids(rows: &[&Routine]) -> Vec<String> {
    if rows.iter().any(|r| r.hidden) {
        return Vec::new();
    }
    rows.iter().map(|r| field(r.row, "id").to_owned()).collect()
}

type BoundRoutine = (String, Vec<(usize, String)>);
type CallResult = (Vec<Value>, Option<BoundRoutine>);

impl Catalog<'_> {
    pub(in crate::analysis) fn procedure(
        &self,
        capture: &Capture,
        owner: &Value,
        f: &Value,
    ) -> Option<CallResult> {
        let lookup = Lookup {
            calls: self,
            capture,
            owner,
            mode: Mode::Routine,
            existing: None,
        };
        let rows = typed_candidates(&lookup, f, None, true);
        let ids = exported_ids(&rows);
        match ids.as_slice() {
            [] => Some((vec![], None)),
            [id] => Some((vec![], Some((id.clone(), slots(rows[0].row, f)?)))),
            _ => Some((vec![ambiguous(owner, &names(&f["funcname"]), &ids)], None)),
        }
    }
}

fn ambiguous(owner: &Value, parts: &[&str], ids: &[String]) -> Value {
    let label = parts.join(".");
    json!({"ownerId":field(owner,"id"),"identifier":label,"reason":"ambiguous","snippet":format!("{label}(...)"),"candidateIds":ids})
}

fn record(
    a: &mut Resolver,
    ids: &[String],
    parts: &[&str],
    node: &Value,
    source: &[&str],
    call: bool,
) -> Option<()> {
    match ids {
        [] => (),
        [id] => {
            let edge = a.edge("calls", id, "parsed");
            a.proof(&edge, node, source, call)?;
        }
        _ => {
            a.result.diagnostics.push(ambiguous(a.owner, parts, ids));
        }
    }
    Some(())
}

pub(super) fn method(a: &mut Resolver, parts: &[&str], oid: &str, at: &Value) -> Option<bool> {
    let name = *parts.last()?;
    let rows = composite(&(&*a).into(), &[name], oid);
    if rows.is_empty() {
        return Some(false);
    }
    let ids = exported_ids(&rows);
    if a.mode != Mode::Standard {
        record(a, &ids, &[name], at, parts, false)?;
    }
    Some(true)
}

pub(super) fn method_shape(a: &Resolver, name: &str, oid: &str) -> Option<(String, bool)> {
    let rows = composite(&a.into(), &[name], oid);
    if rows.is_empty() {
        return None;
    }
    let result = match rows.as_slice() {
        [r] if !r.hidden => {
            let declared = field(r.row, "returnType");
            if declared == oid::ANYELEMENT && input(r) == Some(oid::ANYELEMENT) && !expanded(r) {
                oid
            } else if declared == oid::ANYELEMENT {
                ""
            } else {
                declared
            }
        }
        _ => "",
    };
    Some((
        result.into(),
        rows.iter()
            .any(|r| r.row["aggregate"] == true || r.row["setReturning"] == true),
    ))
}

pub(super) fn single(a: &mut Resolver, f: &Value, scope: &Scope) -> Option<Option<Vec<String>>> {
    let Some(arg) = plain(f) else {
        return Some(None);
    };
    let parts = names(&f["funcname"]);
    let whole = whole_row_source(arg, scope);
    let parameter = whole.is_none()
        && parameter_type(a, arg).is_some_and(|oid| {
            a.calls
                .shapes
                .get(a.calls.base(oid))
                .is_some_and(|sh| sh["relation"].as_str().is_some_and(|id| !id.is_empty()))
        });
    let evaluated = if whole.is_none() && !parameter {
        Some(a.expr(arg, scope)?)
    } else {
        None
    };
    let shape = super::composite::shape(a, arg, scope);
    let catalog_shape = a.calls.shapes.get(a.calls.base(&shape.oid));
    let stored = catalog_shape
        .and_then(|sh| sh["relation"].as_str())
        .and_then(|id| a.catalog.resolved_columns(id))
        .map(|columns| columns.as_slice());
    // The form name(row) can name either a cast, a routine or a projected field.
    let lookup = Lookup::from(&*a);
    let mut chosen = type_or_exact(
        &lookup,
        f,
        &parts,
        arg,
        Some(shape.oid.as_str()).filter(|s| !s.is_empty()),
    );
    if chosen.is_none() {
        let eligible = whole.is_some()
            || parameter
            || shape.fields.is_some()
            || shape.oid == oid::RECORD
            || catalog_shape.is_some_and(|c| c["composite"] == true || !c["relation"].is_null());
        let methods = if eligible {
            composite(&lookup, &parts, &shape.oid)
        } else {
            vec![]
        };
        if !methods.is_empty() {
            chosen = Some(methods);
        }
    }
    if chosen.is_none()
        && let [name] = parts.as_slice()
        && let Some(columns) = whole
            .map(|r| r.columns.as_slice())
            .or(shape.fields.as_deref())
            .or(stored)
    {
        let mut fields = columns.iter().filter(|column| column.name == *name);
        if let Some(first) = fields.next() {
            if fields.next().is_some() {
                return None;
            }
            let ids = first.source_ids.clone();
            a.read_fields(&ids, f, &parts, false, parameter)?;
            return Some(Some(
                if whole.is_some() || parameter || shape.fields.is_some() {
                    ids
                } else {
                    evaluated.unwrap_or_default()
                },
            ));
        }
    }
    if a.mode != Mode::Standard {
        let rows = chosen.unwrap_or_else(|| routine_candidates(&lookup, f, &parts, false));
        let ids = exported_ids(&rows);
        record(a, &ids, &parts, f, &parts, true)?;
    }
    Some(Some(match evaluated {
        Some(ids) => ids,
        None => a.expr(arg, scope)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_types_keep_name_priority_and_last_oid_flags() {
        let capture = Capture {
            version: 160000,
            snapshot: json!({"database": "db"}),
            metadata: crate::catalog::call_type_fixture(&[
                r#"{"name":"t","schema":"first","oid":"501","castTarget":true,"stringType":false,"visible":false}"#,
                r#"{"name":"t","schema":"first","oid":"502","castTarget":true,"stringType":false,"visible":false}"#,
                r#"{"name":"t","schema":"second","oid":"503","castTarget":false,"stringType":false,"visible":true}"#,
                r#"{"name":"t","schema":"pg_catalog","oid":"504","castTarget":false,"stringType":false,"visible":false}"#,
                r#"{"name":"alias","schema":"pg_catalog","oid":"501","castTarget":false,"stringType":true,"visible":false}"#,
            ]),
        };
        let calls = Catalog::new(&capture);
        let owner = json!({"searchPath": ["first", "second", "pg_catalog"]});
        let mut lookup = Lookup {
            calls: &calls,
            capture: &capture,
            owner: &owner,
            mode: Mode::Routine,
            existing: None,
        };
        assert_eq!(named_type(&lookup, &["t"], true), Some("501"));
        assert_eq!(
            named_type(&lookup, &["db", "second", "t"], true),
            Some("503")
        );
        lookup.mode = Mode::View;
        assert_eq!(named_type(&lookup, &["t"], false), Some("503"));
        lookup.mode = Mode::Routine;
        let owner = Value::Null;
        lookup.owner = &owner;
        assert_eq!(named_type(&lookup, &["t"], false), None);
        assert_eq!(named_type(&lookup, &["alias"], false), Some("501"));
        let flags = &calls.flags["501"];
        assert!(flags.string_type && !flags.cast_target);
    }

    #[test]
    fn sql_numbers_only_input_parameters_but_pl_numbers_every_declaration() {
        let mut r = json!({"language":"sql","argModes":["o","b","t","i"],"argNames":["out","both","table_result","val"]});
        assert_eq!(parameter_index(&r, "$1"), Some(1));
        assert_eq!(parameter_index(&r, "$2"), Some(3));
        assert_eq!(parameter_index(&r, "out"), Some(0));
        r["language"] = "plpgsql".into();
        assert_eq!(parameter_index(&r, "$1"), Some(0));
    }
    #[test]
    fn composite_exact_beats_defaulted_variadic_and_polymorphic_inputs() {
        let src = "select s.evaluate(x)";
        let owner = json!({"id":"caller","name":"caller","definition":src});
        let mut c = Capture {
            version: 160000,
            snapshot: json!({"schemas":{"include":null,"exclude":[]}}),
            metadata: vec![],
        };
        for (id, types, mode, var) in [
            ("ordinary", "501", "i", ""),
            ("expanded", "502", "v", "501"),
            ("poly", "2283", "i", ""),
        ] {
            c.metadata.push(("routine".into(),json!({"kind":"f","schema":"s","name":"evaluate","id":id,"argModes":[mode],"inputCount":1,"inputTypes":types,"variadicType":var})));
        }
        let mut parser = super::super::Parser::for_test();
        let mut result = super::super::AnalysisResult::default();
        let catalog = super::super::Catalog::new(&c);
        let mut existing = Default::default();
        let (_, a) = Resolver::parse(
            &catalog,
            &owner,
            Mode::Routine,
            src,
            &mut parser,
            &mut result,
            &mut existing,
        )
        .unwrap();
        let matches = composite(&(&a).into(), &["s", "evaluate"], "501");
        assert_eq!(
            matches
                .iter()
                .map(|r| field(r.row, "id"))
                .collect::<Vec<_>>(),
            ["ordinary"]
        );
    }
    #[test]
    fn fixed_path_competes_per_input_signature_and_reports_ambiguity() {
        let src = "select pick(7), pick(null)";
        let owner = json!({"id":"caller","name":"caller","body":src,"definition":src,"searchPath":["first","second"]});
        let mut c = Capture {
            version: 160000,
            snapshot: json!({"schemas":{"include":null,"exclude":[]}}),
            metadata: vec![],
        };
        for (schema, id, types) in [
            ("first", "f1", "25"),
            ("second", "f2", "23"),
            ("second", "f3", "25"),
        ] {
            c.metadata.push(("routine".into(),json!({"kind":"f","schema":schema,"name":"pick","id":id,"inputCount":1,"inputTypes":types})));
        }
        let mut parser = super::super::Parser::for_test();
        let mut result = super::super::AnalysisResult::default();
        let catalog = super::super::Catalog::new(&c);
        let mut existing = Default::default();
        let (tree, mut a) = Resolver::parse(
            &catalog,
            &owner,
            Mode::Routine,
            src,
            &mut parser,
            &mut result,
            &mut existing,
        )
        .unwrap();
        for call in list(&tree["stmts"][0]["stmt"]["SelectStmt"]["targetList"]) {
            resolve(&mut a, &call["ResTarget"]["val"]["FuncCall"], None, false).unwrap();
        }
        assert_eq!(a.result.edges[0]["target"], "f2");
        assert_eq!(a.result.proofs.len(), 1);
        assert_eq!(
            a.result.diagnostics[0],
            json!({"ownerId":"caller","identifier":"pick","snippet":"pick(...)","reason":"ambiguous","candidateIds":["f1","f2"]})
        );
    }
    #[test]
    fn named_and_variadic_calls_bind_declaration_slots() {
        let r = json!({"kind":"p","argNames":["a","dest","tail"],"argModes":["i","o","v"],"inputCount":2,"defaultCount":0});
        let f = json!({"args":[{},{"NamedArgExpr":{"name":"dest"}},{"NamedArgExpr":{"name":"tail"}}],"func_variadic":true});
        assert_eq!(
            slots(&r, &f).unwrap(),
            [(0, "i".into()), (1, "o".into()), (2, "v".into())]
        );
        let mut f = f;
        f["func_variadic"] = false.into();
        assert!(slots(&r, &f).is_none());
        f["args"] = json!([{}, {}, {}, {}]);
        assert_eq!(slots(&r, &f).unwrap().last(), Some(&(2, "v".into())));
        let defaulted = json!({"kind":"f","argNames":["a","b","out"],"argModes":["i","i","o"],"inputCount":2,"defaultCount":1});
        assert!(slots(&defaulted, &json!({"args":[{"NamedArgExpr":{"name":"a"}}]})).is_some());
        assert!(
            slots(
                &defaulted,
                &json!({"args":[{"NamedArgExpr":{"name":"a"}},{"NamedArgExpr":{"name":"a"}}]})
            )
            .is_none()
        );
    }
}
