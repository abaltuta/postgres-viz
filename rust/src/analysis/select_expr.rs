use super::{Range, Resolver, Rows, Scope, Slot, field, list, merge, names};
use serde_json::Value;
use std::collections::HashSet;

pub(super) fn merge_dependencies<'a>(
    out: &mut Vec<String>,
    ids: impl IntoIterator<Item = &'a String>,
) {
    let mut ids = ids.into_iter();
    while let Some(id) = ids.next() {
        // Keep small projections allocation-free for membership checks. For wide
        // inputs index the whole batch once, preserving first-seen order.
        if out.len() >= 32 {
            let mut seen: HashSet<_> = out.iter().collect();
            let additions: Vec<_> = std::iter::once(id)
                .chain(ids)
                .filter(|id| seen.insert(*id))
                .cloned()
                .collect();
            out.extend(additions);
            return;
        }
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
}

#[test]
fn wide_dependencies_append_only_first_occurrences_in_input_order() {
    let columns: Vec<_> = (0..100).map(|i| format!("column{i}")).collect();
    let mut ids = columns[25..50].to_vec();
    merge_dependencies(&mut ids, columns.iter().rev().chain(&columns));
    let mut expected = columns[25..50].to_vec();
    expected.extend(columns[50..].iter().rev().cloned());
    expected.extend(columns[..25].iter().rev().cloned());
    assert_eq!(ids, expected);
}

pub(super) fn label(mut v: &Value) -> String {
    let mut weak = "";
    loop {
        if let Some(n) = v.get("CollateClause") {
            v = &n["arg"];
            continue;
        }
        if let Some(n) = v.get("TypeCast") {
            if weak.is_empty() {
                weak = names(&n["typeName"]["names"]).last().copied().unwrap_or("");
            }
            v = &n["arg"];
            continue;
        }
        if let Some(n) = v.get("CaseExpr") {
            if weak.is_empty() {
                weak = "case";
            }
            v = &n["defresult"];
            if v.is_null() {
                return weak.into();
            }
            continue;
        }
        if let Some(n) = v.get("A_Indirection") {
            if let Some(field) = names(&n["indirection"])
                .into_iter()
                .rfind(|name| *name != "*")
            {
                return field.into();
            }
            v = &n["arg"];
            continue;
        }
        break;
    }
    let Some((tag, n)) = v.as_object().and_then(|o| o.iter().next()) else {
        return weak.into();
    };
    match tag.as_str() {
        "ColumnRef" => names(&n["fields"])
            .into_iter()
            .rfind(|name| *name != "*")
            .unwrap_or(""),
        "FuncCall" => names(&n["funcname"]).last().copied().unwrap_or(""),
        "JsonObjectConstructor" => "json_object",
        "JsonArrayConstructor" | "JsonArrayQueryConstructor" => "json_array",
        "JsonArrayAgg" => "json_arrayagg",
        "JsonSerializeExpr" => "json_serialize",
        "JsonObjectAgg" => "json_objectagg",
        "JsonFuncExpr" => match field(n, "op") {
            "JSON_EXISTS_OP" => "json_exists",
            "JSON_VALUE_OP" => "json_value",
            "JSON_QUERY_OP" => "json_query",
            _ => "",
        },
        "A_ArrayExpr" => "array",
        "RowExpr" => "row",
        "CoalesceExpr" => "coalesce",
        "GroupingFunc" => "grouping",
        "SubLink" if n["subLinkType"] == "EXISTS_SUBLINK" => "exists",
        "SubLink" if n["subLinkType"] == "ARRAY_SUBLINK" => "array",
        "SQLValueFunction" => {
            return field(n, "op")
                .trim_start_matches("SVFOP_")
                .trim_end_matches("_N")
                .to_ascii_lowercase();
        }
        "A_Expr" if n["kind"] == "AEXPR_NULLIF" => "nullif",
        "MinMaxExpr" | "XmlExpr" => {
            return field(n, "op")
                .trim_start_matches("IS_")
                .to_ascii_lowercase();
        }
        "XmlSerialize" => "xmlserialize",
        "A_Const" | "A_Expr" | "ParamRef" | "SubLink" | "NullTest" | "BooleanTest" | "BoolExpr" => {
            if weak.is_empty() {
                "?column?"
            } else {
                weak
            }
        }
        _ => "",
    }
    .into()
}

impl Resolver<'_, '_> {
    pub(super) fn clause(
        &mut self,
        v: &Value,
        s: &Scope,
        slots: &[Slot],
        group: bool,
    ) -> Option<Vec<String>> {
        let nested = if group && v.get("GroupingSet").is_some() {
            Some(&v["GroupingSet"]["content"])
        } else if group && v["RowExpr"]["row_format"] == "COERCE_IMPLICIT_CAST" {
            Some(&v["RowExpr"]["args"])
        } else {
            None
        };
        if let Some(items) = nested {
            let mut ids = Vec::new();
            for item in list(items) {
                merge(&mut ids, self.clause(item, s, slots, group)?);
            }
            return Some(ids);
        }
        let parts = names(&v["ColumnRef"]["fields"]);
        if let [name] = parts.as_slice()
            && (!group
                || !s.levels.last().is_some_and(|ranges| {
                    ranges
                        .iter()
                        .flat_map(|r| r.slots.iter())
                        .any(|x| x.name == *name)
                }))
        {
            let mut matches = slots.iter().filter(|r| r.name == *name);
            if let Some(slot) = matches.next() {
                if matches.next().is_some() {
                    return None;
                }
                self.read_ids(&slot.ids, &v["ColumnRef"], &parts)?;
                return Some(slot.ids.clone());
            }
        }
        if let Some(slot) = v["A_Const"]["ival"]["ival"]
            .as_u64()
            .and_then(|n| n.checked_sub(1))
            .and_then(|n| slots.get(n as usize))
        {
            return Some(slot.ids.clone());
        }
        self.expr(v, s)
    }
    pub(super) fn tail(
        &mut self,
        n: &Value,
        s: &Scope,
        slots: &[Slot],
    ) -> Option<(Vec<String>, Vec<String>)> {
        let mut limit = self.expr(&n["limitOffset"], s)?;
        merge(&mut limit, self.expr(&n["limitCount"], s)?);
        let mut sort = Vec::new();
        for item in list(&n["sortClause"]) {
            merge(
                &mut sort,
                self.clause(&item["SortBy"]["node"], s, slots, false)?,
            );
        }
        Some((limit, sort))
    }
    pub(super) fn set_operation(&mut self, n: &Value, s: &Scope) -> Option<(Vec<Slot>, Rows)> {
        self.set_operation_anchor(n, s, None)
    }
    pub(super) fn set_operation_anchor(
        &mut self,
        n: &Value,
        s: &Scope,
        cte: Option<&super::cte::Entry>,
    ) -> Option<(Vec<Slot>, Rows)> {
        let (mut slots, mut rows) = self.select_with_rows(&n["larg"], s)?;
        if let Some(entry) = cte {
            self.recursive_anchor(entry, n, s, &mut slots, &rows)?;
        }
        let (right, other) = self.select_with_rows(&n["rarg"], s)?;
        if right.len() != slots.len() {
            return None;
        }
        merge_dependencies(&mut rows.existence, &other.existence);
        merge_dependencies(&mut rows.count, &other.count);
        let op = field(n, "op");
        let value_dependencies = match op {
            "SETOP_UNION" if n["all"] == true => None,
            "SETOP_UNION" => Some(&mut rows.count),
            _ => Some(&mut rows.existence),
        };
        if let Some(ids) = value_dependencies {
            merge_dependencies(ids, slots.iter().chain(&right).flat_map(|col| &col.ids));
        }
        if op == "SETOP_EXCEPT" && n["all"] == true {
            merge_dependencies(&mut rows.existence, &rows.count);
        }
        for (l, r) in slots.iter_mut().zip(right) {
            if cte.is_none() {
                l.shape = super::composite::merge_types(self, &l.shape, &r.shape);
            }
            if op != "SETOP_EXCEPT" {
                merge(&mut l.ids, r.ids);
                merge(&mut l.whole, r.whole);
            }
        }
        let (limit, ordering) = self.tail(n, s, &slots)?;
        merge(&mut rows.existence, limit);
        if n["limitOption"] == "LIMIT_OPTION_WITH_TIES" {
            merge(&mut rows.count, ordering.clone());
        }
        rows.ordering = ordering;
        merge_dependencies(&mut rows.count, &rows.existence);
        if !n["limitOffset"].is_null()
            && n["limitOffset"]["A_Const"]["isnull"] != true
            && n["limitOffset"]["A_Const"]["ival"]
                .as_object()
                .is_none_or(|i| i.get("ival").and_then(Value::as_i64).unwrap_or(0) != 0)
        {
            rows.existence = rows.count.clone();
        }
        Some((slots, rows))
    }
    pub(super) fn expand_star(&mut self, n: &Value, s: &Scope) -> Option<Vec<Slot>> {
        let parts = names(&n["fields"]);
        let (_, qualifier) = parts.split_last()?;
        let ranges: Vec<&Range> = if qualifier.is_empty() {
            s.levels
                .last()?
                .iter()
                .filter(|r| !r.qualified_only)
                .collect()
        } else {
            let name = *qualifier.last()?;
            let mut result = Vec::new();
            for level in s.levels.iter().rev() {
                result.extend(level.iter().filter(|r| {
                    r.name == name
                        && (qualifier.len() < 2 || r.schema == qualifier[qualifier.len() - 2])
                }));
                if !result.is_empty() {
                    break;
                }
            }
            if result.len() != 1 {
                return None;
            }
            result
        };
        let unknown = ranges.iter().any(|r| r.unknown);
        if unknown && self.mode != super::Mode::Routine {
            return None;
        }
        let mut slots: Vec<_> = ranges
            .iter()
            .flat_map(|r| r.slots.iter().cloned())
            .collect();
        let mut ids = Vec::new();
        merge_dependencies(&mut ids, slots.iter().flat_map(|slot| &slot.ids));
        self.record_star(s, &parts, &ids);
        self.read_fields(&ids, n, &parts, false, false)?;
        if unknown {
            slots.push(Slot::default());
        }
        Some(slots)
    }
    pub(super) fn indirection(&mut self, n: &Value, s: &Scope) -> Option<Vec<String>> {
        super::composite::indirection(self, n, s)
    }
}
