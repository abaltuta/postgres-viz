use super::select_expr::merge_dependencies;
use super::{
    ResolvedColumn, Resolver, RowSource, Rows, Scope, cardinality, field, merge, names, oid, rename,
};
use serde_json::{Value, json};
use std::sync::Arc;

fn visible_columns(row_sources: &[RowSource]) -> Vec<&ResolvedColumn> {
    row_sources
        .iter()
        .filter(|r| !r.qualified_only)
        .flat_map(|r| r.columns.iter())
        .collect()
}
fn key(columns: &[&ResolvedColumn], name: &str) -> Option<ResolvedColumn> {
    let mut matching = columns.iter().copied().filter(|s| s.name == name);
    let first = matching.next()?;
    matching.next().is_none().then(|| first.clone())
}

impl Resolver<'_, '_> {
    pub(super) fn join(&mut self, n: &Value, s: &mut Scope) -> Option<()> {
        let start = s.levels.last()?.len();
        self.row_source(&n["larg"], s)?;
        let mid = s.levels.last()?.len();
        self.row_source(&n["rarg"], s)?;
        // ON can see the join operands and outer scopes, but not earlier FROM items.
        let mut local = s.clone();
        local.levels.last_mut()?.drain(..start);
        self.expr(&n["quals"], &local)?;
        let row_sources = s.levels.last_mut()?;
        let kind = field(n, "jointype");
        match kind {
            "JOIN_LEFT" => cardinality::mark_nullable(&mut row_sources[mid..]),
            "JOIN_RIGHT" => cardinality::mark_nullable(&mut row_sources[start..mid]),
            "JOIN_INNER" | "" => {
                let refs = cardinality::nullable_refs(&n["quals"], &local)?;
                if let Some(first) = row_sources.get_mut(start) {
                    merge(&mut first.cardinality.existence, refs.clone());
                    merge(&mut first.cardinality.count, refs);
                }
            }
            "JOIN_FULL" => {}
            _ => return None,
        }
        let mut keys = names(&n["usingClause"]);
        let natural = n["isNatural"] == true;
        if !natural && keys.is_empty() && n["alias"].is_null() {
            return Some(());
        }
        let left = visible_columns(&row_sources[start..mid]);
        let right = visible_columns(&row_sources[mid..]);
        if natural {
            for l in &left {
                if right.iter().any(|r| r.name == l.name) && !keys.contains(&l.name.as_str()) {
                    keys.push(&l.name);
                }
            }
        }
        if keys.is_empty() && n["alias"].is_null() {
            return Some(());
        }
        let mut merged = Vec::new();
        let mut cardinality = Rows::default();
        let inputs = &row_sources[start..];
        merge_dependencies(
            &mut cardinality.existence,
            inputs.iter().flat_map(|r| &r.cardinality.existence),
        );
        merge_dependencies(
            &mut cardinality.count,
            inputs.iter().flat_map(|r| &r.cardinality.count),
        );
        for k in &keys {
            let l = key(&left, k)?;
            let r = key(&right, k)?;
            let mut ids = l.source_ids.clone();
            merge(&mut ids, r.source_ids.clone());
            self.read_ids(&ids, &json!({"location":-1}), &[k])?;
            merged.push(match kind {
                "JOIN_LEFT" => l,
                "JOIN_RIGHT" => r,
                _ => {
                    let shape = if l.shape.oid == r.shape.oid {
                        l.shape
                    } else {
                        Default::default()
                    };
                    let mut whole = l.whole;
                    merge(&mut whole, r.whole);
                    ResolvedColumn {
                        name: (*k).into(),
                        source_ids: ids,
                        shape,
                        whole,
                    }
                }
            });
        }
        let mut columns = merged.clone();
        columns.extend(
            left.iter()
                .chain(&right)
                .copied()
                .filter(|s| !keys.contains(&s.name.as_str()))
                .cloned(),
        );
        rename(&mut columns, &n["alias"]["colnames"])?;
        let output = RowSource {
            name: field(&n["alias"], "aliasname").into(),
            columns: Arc::new(columns),
            unknown: inputs.iter().any(|r| r.unknown),
            row_type: oid::RECORD.into(),
            cardinality,
            ..RowSource::default()
        };
        if output.name.is_empty() {
            // These names still bind their original operands, while a bare column
            // or star sees each USING column only once in the joined output.
            for r in &mut row_sources[start..] {
                r.qualified_only = true;
                r.cardinality.existence.clear();
                r.cardinality.count.clear();
            }
            if let Some(alias) = n["join_using_alias"]["aliasname"].as_str() {
                row_sources.push(RowSource {
                    name: alias.into(),
                    columns: Arc::new(merged),
                    row_type: oid::RECORD.into(),
                    qualified_only: true,
                    ..RowSource::default()
                });
            }
        } else {
            row_sources.truncate(start);
        }
        row_sources.push(output);
        Some(())
    }
}
