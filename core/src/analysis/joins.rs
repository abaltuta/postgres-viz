use super::{Range, Resolver, Rows, Scope, Slot, cardinality, field, merge, names, oid, rename};
use serde_json::{Value, json};
use std::sync::Arc;

fn visible_slots(ranges: &[Range]) -> Vec<&Slot> {
    ranges
        .iter()
        .filter(|r| !r.qualified_only)
        .flat_map(|r| r.slots.iter())
        .collect()
}
fn key(slots: &[&Slot], name: &str) -> Option<Slot> {
    let mut matching = slots.iter().copied().filter(|s| s.name == name);
    let first = matching.next()?;
    matching.next().is_none().then(|| first.clone())
}

impl Resolver<'_, '_> {
    pub(super) fn join(&mut self, n: &Value, s: &mut Scope) -> Option<()> {
        let start = s.levels.last()?.len();
        self.range(&n["larg"], s)?;
        let mid = s.levels.last()?.len();
        self.range(&n["rarg"], s)?;
        let mut local = s.clone();
        local.levels.last_mut()?.drain(..start);
        self.expr(&n["quals"], &local)?;
        let ranges = s.levels.last_mut()?;
        let kind = field(n, "jointype");
        match kind {
            "JOIN_LEFT" => cardinality::mark_nullable(&mut ranges[mid..]),
            "JOIN_RIGHT" => cardinality::mark_nullable(&mut ranges[start..mid]),
            "JOIN_INNER" | "" => {
                let refs = cardinality::nullable_refs(&n["quals"], &local)?;
                if let Some(first) = ranges.get_mut(start) {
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
        let left = visible_slots(&ranges[start..mid]);
        let right = visible_slots(&ranges[mid..]);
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
        for r in &ranges[start..] {
            merge(&mut cardinality.existence, r.cardinality.existence.clone());
            merge(&mut cardinality.count, r.cardinality.count.clone());
        }
        for k in &keys {
            let l = key(&left, k)?;
            let r = key(&right, k)?;
            let mut ids = l.ids.clone();
            merge(&mut ids, r.ids.clone());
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
                    Slot {
                        name: (*k).into(),
                        ids,
                        shape,
                        whole,
                    }
                }
            });
        }
        let mut slots = merged.clone();
        slots.extend(
            left.iter()
                .chain(&right)
                .copied()
                .filter(|s| !keys.contains(&s.name.as_str()))
                .cloned(),
        );
        rename(&mut slots, &n["alias"]["colnames"])?;
        let output = Range {
            name: field(&n["alias"], "aliasname").into(),
            slots: Arc::new(slots),
            unknown: ranges[start..].iter().any(|r| r.unknown),
            row_type: oid::RECORD.into(),
            cardinality,
            ..Range::default()
        };
        if output.name.is_empty() {
            // These names still bind their original operands, while a bare column
            // or star sees the joined output with one slot per USING column.
            for r in &mut ranges[start..] {
                r.qualified_only = true;
                r.cardinality.existence.clear();
                r.cardinality.count.clear();
            }
            if let Some(alias) = n["join_using_alias"]["aliasname"].as_str() {
                ranges.push(Range {
                    name: alias.into(),
                    slots: Arc::new(merged),
                    row_type: oid::RECORD.into(),
                    qualified_only: true,
                    ..Range::default()
                });
            }
        } else {
            ranges.truncate(start);
        }
        ranges.push(output);
        Some(())
    }
}
