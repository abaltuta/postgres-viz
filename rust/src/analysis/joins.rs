use super::{Range, Resolver, Rows, Scope, Slot, cardinality, field, merge, names, rename};
use serde_json::{Value, json};

fn visible_slots(ranges: &[Range]) -> Vec<Slot> {
    ranges
        .iter()
        .filter(|r| !r.qualified_only)
        .flat_map(|r| r.slots.clone())
        .collect()
}
fn key(slots: &[Slot], name: &str) -> Option<Slot> {
    let mut matching = slots.iter().filter(|s| s.name == name);
    let first = matching.next()?;
    matching.next().is_none().then(|| first.clone())
}

impl Resolver<'_> {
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
        let left = visible_slots(&ranges[start..mid]);
        let right = visible_slots(&ranges[mid..]);
        let mut keys = names(&n["usingClause"]);
        if n["isNatural"] == true {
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
        let mut output = Range {
            name: field(&n["alias"], "aliasname").into(),
            slots: merged.clone(),
            unknown: ranges[start..].iter().any(|r| r.unknown),
            row_type: "2249".into(),
            cardinality,
            ..Range::default()
        };
        output.slots.extend(
            left.iter()
                .chain(&right)
                .filter(|s| !keys.contains(&s.name.as_str()))
                .cloned(),
        );
        rename(&mut output.slots, &n["alias"]["colnames"])?;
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
                    slots: merged,
                    row_type: "2249".into(),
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
