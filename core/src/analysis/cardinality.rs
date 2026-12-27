use super::select_expr::merge_dependencies;
use super::{Mode, ResolvedColumn, Resolver, RowSource, Scope, calls, field, list, merge, names};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Debug, Default)]
pub(super) struct Rows {
    pub(super) existence: Vec<String>,
    pub(super) count: Vec<String>,
    pub(super) ordering: Vec<String>,
    pub(super) null_extension: Vec<String>,
}

impl Rows {
    pub(super) fn apply_offset(&mut self, offset: &Value) {
        merge_dependencies(&mut self.count, &self.existence);
        let literal = &offset["A_Const"];
        // The parser omits the inner ival field for integer zero.
        if !offset.is_null()
            && literal["isnull"] != true
            && literal["ival"]
                .as_object()
                .is_none_or(|integer| integer.get("ival").and_then(Value::as_i64).unwrap_or(0) != 0)
        {
            self.existence.clone_from(&self.count);
        }
    }
}

pub(super) fn mark_nullable(row_sources: &mut [RowSource]) {
    for row_source in row_sources {
        merge(
            &mut row_source.cardinality.null_extension,
            std::mem::take(&mut row_source.cardinality.existence),
        );
    }
}

pub(super) fn nullable_refs(value: &Value, scope: &Scope) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    nullable_walk(value, scope, &mut ids)?;
    Some(ids)
}

fn nullable_walk(value: &Value, scope: &Scope, refs: &mut Vec<String>) -> Option<()> {
    let nullable = scope
        .levels
        .iter()
        .flatten()
        .any(|r| !r.cardinality.null_extension.is_empty());
    if !nullable {
        return Some(());
    }
    if value.get("SelectStmt").is_some() {
        // Correlated subqueries need nullable origins carried through resolved columns.
        return None;
    }
    if let Some(column) = value.get("ColumnRef") {
        let parts = names(&column["fields"]);
        let (&name, qualifier) = parts.split_last()?;
        for row_sources in scope.levels.iter().rev() {
            let mut matching = row_sources.iter().filter(|r| {
                let grouped = match qualifier {
                    [] => true,
                    [table] => r.name == *table,
                    [schema, table] => r.schema == *schema && r.name == *table,
                    _ => false,
                };
                grouped && r.columns.iter().any(|column| column.name == name)
            });
            if let Some(found) = matching.next() {
                if matching.next().is_some() {
                    return None;
                }
                merge(refs, found.cardinality.null_extension.clone());
                return Some(());
            }
        }
        // A whole-row null check can also observe a missing lateral row.
        if qualifier.is_empty()
            && let Some(row_source) = scope.levels.iter().rev().flatten().find(|r| r.name == name)
        {
            merge(refs, row_source.cardinality.null_extension.clone());
        }
        return Some(());
    }
    if let Some(items) = value.as_array() {
        for item in items {
            nullable_walk(item, scope, refs)?;
        }
    } else if let Some(fields) = value.as_object() {
        for field in fields.values() {
            nullable_walk(field, scope, refs)?;
        }
    }
    Some(())
}

pub(super) fn sublink(a: &mut Resolver, n: &Value, scope: &Scope) -> Option<Vec<String>> {
    let kind = field(n, "subLinkType");
    if !matches!(kind, "EXISTS_SUBLINK" | "EXPR_SUBLINK" | "ARRAY_SUBLINK") {
        return None;
    }
    let (columns, rows) = a.select_with_rows(&n["subselect"]["SelectStmt"], scope)?;
    if kind == "EXISTS_SUBLINK" {
        return Some(rows.existence);
    }
    if columns.iter().any(|column| column.name.is_empty()) {
        let mut ids = Vec::new();
        for column in columns {
            merge(&mut ids, column.source_ids);
        }
        if kind == "ARRAY_SUBLINK" {
            merge(&mut ids, rows.ordering);
        }
        return Some(ids);
    }
    let [column] = columns.as_slice() else {
        return None;
    };
    super::composite::remember_sublink(a, n, column);
    let mut ids = column.source_ids.clone();
    if kind == "ARRAY_SUBLINK" {
        merge(&mut ids, rows.ordering);
    }
    Some(ids)
}

fn accepts_positional(routine: &Value, count: usize) -> bool {
    if let Some(input) = routine["inputCount"].as_u64() {
        let defaults = routine["defaultCount"].as_u64().unwrap_or(0);
        return (count as u64) >= input.saturating_sub(defaults)
            && ((count as u64) <= input || !field(routine, "variadicType").is_empty());
    }
    true
}

fn shadowed_pinned_set(a: &Resolver, call: &Value, qualified: bool, name: &str) -> bool {
    let count = list(&call["args"]).len();
    a.calls
        .view_functions
        .get(&("scalar_range_shadow", a.id()))
        .into_iter()
        .flatten()
        .any(|row| {
            row["name"] == name
                && (if qualified {
                    row["schema"] == "pg_catalog"
                } else {
                    row["visible"] == true
                })
                && accepts_positional(row, count)
        })
}

fn proven_series(a: &Resolver, call: &Value) -> bool {
    let parts = names(&call["funcname"]);
    if !matches!(
        parts.as_slice(),
        ["generate_series"] | ["pg_catalog", "generate_series"]
    ) {
        return false;
    }
    let count = list(&call["args"]).len();
    (2..=4).contains(&count)
        && !a
            .calls
            .view_functions
            .get(&("series_overload_view", a.id()))
            .into_iter()
            .flatten()
            .any(|row| {
                (parts.len() == 1 || row["schema"] == "pg_catalog")
                    && accepts_positional(row, count)
            })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FunctionShape {
    Scalar,
    Aggregate,
    Set,
    Unknown,
}

fn shape(a: &Resolver, call: &Value, scope: Option<&Scope>) -> FunctionShape {
    if !call["over"].is_null() {
        return FunctionShape::Scalar;
    }
    let parts = names(&call["funcname"]);
    let Some(name) = parts.last() else {
        return FunctionShape::Unknown;
    };
    let builtin = matches!(parts.as_slice(), [_] | ["pg_catalog", _]);
    if let Some((aggregate, set)) = calls::function_kind(a, call, scope) {
        return if aggregate {
            FunctionShape::Aggregate
        } else if set {
            FunctionShape::Set
        } else {
            FunctionShape::Scalar
        };
    }
    if builtin {
        if shadowed_pinned_set(a, call, parts.len() == 2, name) {
            return FunctionShape::Scalar;
        }
        if a.calls.builtins.contains(&("pinned_set_function", *name)) {
            return FunctionShape::Set;
        }
        let mut candidates = a
            .calls
            .routines_named(name)
            .filter(|(hidden, row)| {
                *hidden
                    && row["schema"] == "pg_catalog"
                    && accepts_positional(row, list(&call["args"]).len())
            })
            .peekable();
        if candidates.peek().is_some() && candidates.all(|(_, row)| row["aggregate"] == true) {
            return FunctionShape::Aggregate;
        }
        if a.calls
            .builtins
            .contains(&("scalar_builtin_function", *name))
        {
            return FunctionShape::Scalar;
        }
    }
    FunctionShape::Unknown
}

pub(super) fn range_function(a: &mut Resolver, n: &Value, s: &mut Scope) -> Option<RowSource> {
    let funcs = list(&n["functions"]);
    let mut row_source = RowSource::default();
    let columns = Arc::make_mut(&mut row_source.columns);
    let mut unknown_width = false;
    for (i, function) in funcs.iter().enumerate() {
        let [expr, definitions] = list(&function["List"]["items"]) else {
            return None;
        };
        let call = expr.get("FuncCall")?;
        let name = names(&call["funcname"]).last()?.to_string();
        if i == 0 {
            row_source.name = name.clone();
        }
        let ids = a.expr(expr, s)?;
        let series = a.mode == Mode::View && proven_series(a, call);
        let form = shape(a, call, Some(s));
        if a.mode == Mode::View
            && (series || form == FunctionShape::Set || form == FunctionShape::Aggregate)
        {
            merge(&mut row_source.cardinality.existence, ids.clone());
        } else if a.mode == Mode::View && form == FunctionShape::Unknown && !ids.is_empty() {
            // Width and cardinality are independent. If the function could
            // return a set, do not claim a native view result without proof.
            return None;
        }
        let mut cols = list(&definitions["List"]["items"]);
        if funcs.len() == 1 && cols.is_empty() {
            cols = list(&n["coldeflist"]);
        }
        if !cols.is_empty() {
            if unknown_width {
                return None;
            }
            for col in cols {
                columns.push(ResolvedColumn {
                    name: field(&col["ColumnDef"], "colname").into(),
                    source_ids: Vec::new(),
                    ..ResolvedColumn::default()
                });
            }
        } else if series
            || matches!(name.as_str(), "generate_series" | "unnest")
                && matches!(names(&call["funcname"]).as_slice(), [_] | ["pg_catalog", _])
                && (name == "generate_series" && a.mode != Mode::View
                    || name == "unnest" && literal_scalar_array(call))
                && (names(&call["funcname"]).len() > 1
                    || !a
                        .calls
                        .routines_named(&name)
                        .any(|(hidden, row)| !hidden && row["schema"] != "pg_catalog"))
        {
            if unknown_width {
                return None;
            }
            let name = if funcs.len() == 1 {
                n["alias"]["aliasname"]
                    .as_str()
                    .map_or(name.clone(), str::to_owned)
            } else {
                name
            };
            columns.push(ResolvedColumn {
                name,
                source_ids: if series { ids } else { Vec::new() },
                ..ResolvedColumn::default()
            });
        } else {
            unknown_width = true;
        }
    }
    let aliases = names(&n["alias"]["colnames"]);
    let known_outputs = columns.len();
    if n["ordinality"] == true && (!unknown_width || aliases.len() <= known_outputs) {
        columns.push(ResolvedColumn {
            name: "ordinality".into(),
            source_ids: Vec::new(),
            ..ResolvedColumn::default()
        });
    }
    if unknown_width {
        columns.resize_with(aliases.len().max(columns.len()), ResolvedColumn::default);
    }
    row_source.unknown = unknown_width;
    row_source.cardinality.count = row_source.cardinality.existence.clone();
    Some(row_source)
}

fn literal_scalar_array(call: &Value) -> bool {
    let [arg] = list(&call["args"]) else {
        return false;
    };
    let items = list(&arg["A_ArrayExpr"]["elements"]);
    !items.is_empty() && items.iter().all(|v| v.get("A_Const").is_some())
}

pub(super) fn xml_table(a: &mut Resolver, n: &Value, scope: &Scope) -> Option<RowSource> {
    let mut ids = a.expr(&n["docexpr"], scope)?;
    merge(&mut ids, a.expr(&n["rowexpr"], scope)?);
    for namespace in list(&n["namespaces"]) {
        merge(
            &mut ids,
            a.expr(&namespace["RangeTableFuncNs"]["ns_uri"], scope)?,
        );
    }
    let mut columns = Vec::new();
    for column in list(&n["columns"]) {
        let col = column.get("RangeTableFuncCol")?;
        let mut values = Vec::new();
        if col["for_ordinality"] != true {
            values = ids.clone();
            merge(&mut values, a.expr(&col["coldefexpr"], scope)?);
            merge(&mut values, a.expr(&col["colexpr"], scope)?);
        }
        columns.push(ResolvedColumn {
            name: field(col, "colname").to_owned(),
            source_ids: values,
            ..ResolvedColumn::default()
        });
    }
    Some(RowSource {
        name: "xmltable".into(),
        columns: Arc::new(columns),
        cardinality: Rows {
            existence: ids.clone(),
            count: ids,
            ..Rows::default()
        },
        ..RowSource::default()
    })
}

pub(super) fn json_table(a: &mut Resolver, n: &Value, scope: &Scope) -> Option<RowSource> {
    let mut ids = a.expr(&n["context_item"]["raw_expr"], scope)?;
    merge(&mut ids, a.expr(&n["pathspec"]["string"], scope)?);
    let mut passing = BTreeMap::new();
    for argument in list(&n["passing"]) {
        let arg = argument.get("JsonArgument")?;
        passing.insert(field(arg, "name"), a.expr(&arg["val"]["raw_expr"], scope)?);
    }
    merge(&mut ids, json_path_inputs(n, &passing));
    let mut common = ids.clone();
    merge(&mut common, a.expr(&n["on_error"]["expr"], scope)?);
    let mut row_source = RowSource {
        name: "json_table".into(),
        cardinality: Rows {
            existence: ids,
            ..Rows::default()
        },
        ..RowSource::default()
    };
    json_columns(a, n, scope, &passing, &common, &mut row_source)?;
    merge(
        &mut row_source.cardinality.count,
        row_source.cardinality.existence.clone(),
    );
    Some(row_source)
}

fn json_columns(
    a: &mut Resolver,
    n: &Value,
    scope: &Scope,
    passing: &BTreeMap<&str, Vec<String>>,
    common: &[String],
    out: &mut RowSource,
) -> Option<()> {
    for column in list(&n["columns"]) {
        let col = column.get("JsonTableColumn")?;
        let kind = field(col, "coltype");
        if kind == "JTC_FOR_ORDINALITY" {
            Arc::make_mut(&mut out.columns).push(ResolvedColumn {
                name: field(col, "name").into(),
                source_ids: Vec::new(),
                ..ResolvedColumn::default()
            });
            continue;
        }
        let mut ids = common.to_vec();
        if kind != "JTC_NESTED" {
            merge(&mut ids, a.expr(&col["on_empty"]["expr"], scope)?);
            merge(&mut ids, a.expr(&col["on_error"]["expr"], scope)?);
        }
        let mut path_ids = a.expr(&col["pathspec"]["string"], scope)?;
        merge(&mut path_ids, json_path_inputs(col, passing));
        merge(&mut ids, path_ids.clone());
        if kind == "JTC_NESTED" {
            json_columns(a, col, scope, passing, &ids, out)?;
            merge(&mut out.cardinality.count, path_ids);
        } else {
            Arc::make_mut(&mut out.columns).push(ResolvedColumn {
                name: field(col, "name").into(),
                source_ids: ids,
                ..ResolvedColumn::default()
            });
        }
    }
    Some(())
}

fn json_path_inputs(n: &Value, passing: &BTreeMap<&str, Vec<String>>) -> Vec<String> {
    let mut refs = Vec::new();
    if passing.is_empty() || n["pathspec"].is_null() {
        return refs;
    }
    let all = || {
        let mut refs = Vec::new();
        for ids in passing.values() {
            merge(&mut refs, ids.clone());
        }
        refs
    };
    let Some(path) = n["pathspec"]["string"]["A_Const"]["sval"]["sval"].as_str() else {
        return all();
    };
    let mut at = 0;
    let bytes = path.as_bytes();
    while at < bytes.len() {
        if bytes[at..].starts_with(b"/*") {
            let Some(end) = path[at + 2..].find("*/") else {
                return all();
            };
            at += end + 4;
            continue;
        }
        let variable = bytes[at] == b'$';
        if variable {
            at += 1;
        }
        if bytes.get(at) == Some(&b'"') {
            let start = at;
            at += 1;
            while at < bytes.len() && bytes[at] != b'"' {
                if bytes[at] == b'\\' {
                    at += 1;
                }
                at += 1;
            }
            if at >= bytes.len() {
                return all();
            }
            at += 1;
            if variable {
                let Ok(name) = serde_json::from_str::<String>(&path[start..at]) else {
                    return all();
                };
                if let Some(ids) = passing.get(name.as_str()) {
                    merge(&mut refs, ids.clone());
                }
            }
        } else if variable {
            let start = at;
            const DELIMS: &[u8] = b"?%$.[]{}()|&!=<>@#,*:/+\\\" \t\n\r\x0c-";
            while at < bytes.len() && !DELIMS.contains(&bytes[at]) {
                at += 1;
            }
            if start != at
                && let Some(ids) = passing.get(&path[start..at])
            {
                merge(&mut refs, ids.clone());
            }
        } else {
            at += 1;
        }
    }
    refs
}

fn contains_local_aggregate(a: &Resolver, s: &Scope, value: &Value) -> bool {
    if value.get("SelectStmt").is_some() {
        return false;
    }
    if let Some(call) = value.get("FuncCall")
        && shape(a, call, None) == FunctionShape::Aggregate
    {
        let (mut local, mut outer) = (false, false);
        aggregate_refs(call, s, &mut local, &mut outer);
        if local || !outer {
            return true;
        }
    }
    value
        .as_array()
        .is_some_and(|xs| xs.iter().any(|v| contains_local_aggregate(a, s, v)))
        || value
            .as_object()
            .is_some_and(|m| m.values().any(|v| contains_local_aggregate(a, s, v)))
}

fn aggregate_refs(value: &Value, s: &Scope, local: &mut bool, outer: &mut bool) {
    if value.get("SelectStmt").is_some() {
        *outer = true;
        return;
    }
    if let Some(reference) = value.get("ColumnRef") {
        let parts = names(&reference["fields"]);
        let local_scope = Scope {
            levels: s.levels.last().cloned().into_iter().collect(),
            ..Scope::default()
        };
        if local_scope.lookup(&parts).is_some() {
            *local = true;
        } else {
            *outer = true;
        }
        return;
    }
    if let Some(xs) = value.as_array() {
        for x in xs {
            aggregate_refs(x, s, local, outer);
        }
    }
    if let Some(map) = value.as_object() {
        for v in map.values() {
            aggregate_refs(v, s, local, outer);
        }
    }
}

fn can_expand(a: &Resolver, scope: &Scope, value: &Value) -> bool {
    if value.get("SelectStmt").is_some() {
        return false;
    }
    if let Some(call) = value.get("FuncCall")
        && matches!(
            shape(a, call, Some(scope)),
            FunctionShape::Set | FunctionShape::Unknown
        )
    {
        return true;
    }
    if super::composite::set_method(a, value, scope) {
        return true;
    }
    if let Some(operator) = names(&value["A_Expr"]["name"]).last()
        && a.calls
            .builtins
            .contains(&("set_returning_operator", *operator))
    {
        return true;
    }
    value
        .as_array()
        .is_some_and(|xs| xs.iter().any(|v| can_expand(a, scope, v)))
        || value
            .as_object()
            .is_some_and(|m| m.values().any(|v| can_expand(a, scope, v)))
}

pub(super) struct Clauses {
    pub(super) having: Vec<String>,
    pub(super) group: Vec<String>,
    pub(super) limit: Vec<String>,
    pub(super) sort: Vec<String>,
    pub(super) distinct: Vec<String>,
}

pub(super) fn finalize(
    a: &Resolver,
    n: &Value,
    s: &Scope,
    columns: &[ResolvedColumn],
    clauses: Clauses,
) -> Option<Rows> {
    let mut rows = Rows {
        ordering: clauses.sort,
        ..Rows::default()
    };
    let row_sources = s.levels.last()?;
    let filters = nullable_refs(&n["whereClause"], s)?;
    let input_existence = || {
        row_sources
            .iter()
            .flat_map(|r| &r.cardinality.existence)
            .chain(&filters)
    };
    let input_count = || row_sources.iter().flat_map(|r| &r.cardinality.count);
    let aggregate = |expr| contains_local_aggregate(a, s, expr);
    let single_group = list(&n["groupClause"]).is_empty()
        && (!n["havingClause"].is_null()
            || ["targetList", "sortClause", "distinctClause", "windowClause"]
                .iter()
                .any(|k| aggregate(&n[*k])));
    if !single_group {
        merge_dependencies(&mut rows.existence, input_existence());
        merge_dependencies(&mut rows.count, input_count());
    }
    let mut expands = false;
    let mut aggregate_target = false;
    if !list(&n["targetList"]).is_empty() {
        if list(&n["targetList"]).len() != columns.len() {
            if list(&n["targetList"])
                .iter()
                .any(|t| can_expand(a, s, &t["ResTarget"]["val"]))
            {
                return None;
            }
        } else {
            for (target, column) in list(&n["targetList"]).iter().zip(columns) {
                let expr = &target["ResTarget"]["val"];
                if can_expand(a, s, expr) {
                    merge(&mut rows.existence, column.source_ids.clone());
                    aggregate_target |= aggregate(expr);
                    expands = true;
                }
            }
        }
    }
    merge(&mut rows.existence, nullable_refs(&n["havingClause"], s)?);
    merge(&mut rows.existence, clauses.having);
    if aggregate_target || aggregate(&n["havingClause"]) || can_expand(a, s, &n["havingClause"]) {
        merge_dependencies(&mut rows.existence, input_count().chain(input_existence()));
    }
    if !n["havingClause"].is_null() {
        merge(&mut rows.existence, clauses.group.clone());
    }
    let fixed = single_group && !expands;
    let distinct = list(&n["distinctClause"]);
    if !fixed && matches!(distinct, [item] if item.as_object().is_some_and(|node| node.is_empty()))
    {
        merge_dependencies(
            &mut rows.count,
            columns.iter().flat_map(|column| &column.source_ids),
        );
    }
    merge(&mut rows.count, clauses.group);
    merge(&mut rows.existence, clauses.limit);
    if !fixed && n["limitOption"] == "LIMIT_OPTION_WITH_TIES" {
        merge(&mut rows.count, rows.ordering.clone());
    }
    if !fixed {
        merge(&mut rows.count, clauses.distinct);
    }
    rows.apply_offset(&n["limitOffset"]);
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn positional_arity_uses_catalog_counts() {
        let mut row = json!({"inputCount":2,"defaultCount":1,"callParameters":[]});
        assert!(!accepts_positional(&row, 0));
        assert!(accepts_positional(&row, 1));
        assert!(accepts_positional(&row, 2));
        assert!(!accepts_positional(&row, 3));
        row["variadicType"] = json!("23");
        assert!(accepts_positional(&row, 3));
        assert!(accepts_positional(&json!({}), 3));
    }

    #[test]
    fn offset_promotes_count_dependencies_only_when_it_can_skip_rows() {
        for (offset, skips) in [
            (Value::Null, false),
            (json!({"A_Const":{"isnull":true}}), false),
            (
                json!({"TypeCast":{"arg":{"A_Const":{"isnull":true}}}}),
                true,
            ),
            (json!({"A_Const":{"ival":{}}}), false),
            (json!({"A_Const":{"ival":{"ival":0}}}), false),
            (json!({"A_Const":{"ival":{"ival":1}}}), true),
            (json!({"ParamRef":{"number":1}}), true),
        ] {
            let mut rows = Rows {
                existence: vec!["filter".into()],
                count: vec!["rank".into()],
                ..Rows::default()
            };
            rows.apply_offset(&offset);
            assert_eq!(rows.count, ["rank", "filter"]);
            if skips {
                assert_eq!(rows.existence, rows.count);
            } else {
                assert_eq!(rows.existence, ["filter"]);
            }
        }
    }

    #[test]
    fn scalar_shadow_respects_visibility_and_explicit_schema_without_pinned_inventory() {
        use super::super::{AddedEdges, Catalog, Changes};
        use crate::catalog::Capture;

        let capture = Capture {
            snapshot: json!({}),
            metadata: vec![(
                "scalar_range_shadow".into(),
                json!({"id":"v","schema":"s","name":"series","visible":true,"inputCount":0}),
            )],
            version: 160000,
        };
        let catalog = Catalog::new(&capture);
        let owner = json!({"id":"v"});
        let mut changes = Changes::default();
        let mut edges = AddedEdges::default();
        let resolver = Resolver::with_tokens(
            &catalog,
            &owner,
            Mode::View,
            "",
            Vec::new(),
            &mut changes,
            &mut edges,
        );
        let mut call = json!({"funcname":[{"String":{"sval":"series"}}]});
        assert!(shape(&resolver, &call, None) == FunctionShape::Scalar);
        call["funcname"]
            .as_array_mut()
            .unwrap()
            .insert(0, json!({"String":{"sval":"pg_catalog"}}));
        assert!(shape(&resolver, &call, None) == FunctionShape::Unknown);
    }

    #[test]
    fn optional_range_affects_count_and_filters_but_not_plain_existence() {
        let mut optional = RowSource {
            name: "optional".into(),
            columns: Arc::new(vec![ResolvedColumn {
                name: "constant_value".into(),
                source_ids: Vec::new(),
                ..ResolvedColumn::default()
            }]),
            cardinality: Rows {
                existence: vec!["input".into()],
                count: vec!["input".into()],
                ..Rows::default()
            },
            ..RowSource::default()
        };
        mark_nullable(std::slice::from_mut(&mut optional));
        assert!(optional.cardinality.existence.is_empty());
        assert_eq!(optional.cardinality.count, ["input"]);
        let scope = Scope {
            levels: vec![vec![optional]],
            ..Scope::default()
        };
        let reference = json!({"NullTest":{"arg":{"ColumnRef":{"fields":[
            {"String":{"sval":"optional"}}, {"String":{"sval":"constant_value"}}
        ]}}}});
        assert_eq!(nullable_refs(&reference, &scope).unwrap(), ["input"]);
        assert!(nullable_refs(&Value::Null, &scope).unwrap().is_empty());
    }

    #[test]
    fn json_path_ignores_variables_in_strings_and_comments() {
        let bindings = BTreeMap::from([
            ("used", vec!["used-id".into()]),
            ("with space", vec!["space-id".into()]),
            ("ignored", vec!["ignored-id".into()]),
        ]);
        let path = json!({"pathspec":{"string":{"A_Const":{"sval":{"sval":
            r#"$[*] ? (@ >= $used && @ < $"with space" && "$ignored" == "$ignored" /* $ignored */)"#
        }}}}});
        assert_eq!(json_path_inputs(&path, &bindings), ["used-id", "space-id"]);
        assert_eq!(
            json_path_inputs(&json!({}), &bindings),
            Vec::<String>::new()
        );
    }

    #[test]
    fn json_path_falls_back_to_all_arguments_when_uninspectable() {
        let bindings = BTreeMap::from([("a", vec!["a1".into()]), ("b", vec!["b1".into()])]);
        let path = json!({"pathspec":{"string":{"ParamRef":{"number":1}}}});
        assert_eq!(json_path_inputs(&path, &bindings), ["a1", "b1"]);
    }
}
