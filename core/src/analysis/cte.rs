use super::{Resolver, Rows, Scope, Slot, field, list, merge, names, rename};
use serde_json::Value;
use std::{cell::RefCell, rc::Rc};

pub(super) type Entry = Rc<RefCell<Binding>>;
pub(super) struct Binding {
    definition: Value,
    depth: usize,
    resolving: bool,
    done: bool,
    referenced: bool,
    slots: Rc<Vec<Slot>>,
    rows: Rows,
    mark: Vec<String>,
}

fn bind(entry: &Entry, mut slots: Vec<Slot>, rows: &Rows) -> Option<()> {
    let mut entry = entry.borrow_mut();
    let c = &entry.definition;
    rename(&mut slots, &c["aliascolnames"])?;
    let key = |items: &Value| {
        let mut ids = Vec::new();
        for name in names(items) {
            let mut matches = slots.iter().filter(|s| s.name == name);
            if let Some(first) = matches.next()
                && matches.next().is_none()
            {
                merge(&mut ids, first.ids.clone());
            }
        }
        ids
    };
    let search = &c["search_clause"];
    let cycle = &c["cycle_clause"];
    let mut generated = Vec::new();
    if !search.is_null() {
        generated.push(Slot {
            name: field(search, "search_seq_column").into(),
            ids: key(&search["search_col_list"]),
            ..Slot::default()
        });
    }
    if !cycle.is_null() {
        let path = key(&cycle["cycle_col_list"]);
        let mut mark = path.clone();
        merge(&mut mark, entry.mark.clone());
        generated.push(Slot {
            name: field(cycle, "cycle_mark_column").into(),
            ids: mark,
            ..Slot::default()
        });
        generated.push(Slot {
            name: field(cycle, "cycle_path_column").into(),
            ids: path,
            ..Slot::default()
        });
    }
    slots.extend(generated);
    entry.slots = Rc::new(slots);
    entry.rows = rows.clone();
    Some(())
}

impl Resolver<'_, '_> {
    pub(super) fn with(&mut self, n: &Value, s: &mut Scope) -> Option<()> {
        let Some(with) = n.get("withClause") else {
            return Some(());
        };
        let recursive = with["recursive"] == true;
        for item in list(&with["ctes"]) {
            let c = &item["CommonTableExpr"];
            let name = field(c, "ctename").to_owned();
            if recursive {
                s.ctes.remove(&name);
                s.cte_rows.remove(&name);
                s.lazy.insert(
                    name,
                    Rc::new(RefCell::new(Binding {
                        definition: c.clone(),
                        depth: s.levels.len(),
                        resolving: false,
                        done: false,
                        referenced: false,
                        slots: Rc::default(),
                        rows: Rows::default(),
                        mark: Vec::new(),
                    })),
                );
            } else {
                let (mut slots, rows) = if let Some(q) = c["ctequery"].get("SelectStmt") {
                    self.select_with_rows(q, s)?
                } else {
                    (self.stmt_slots(&c["ctequery"], s)?, Rows::default())
                };
                rename(&mut slots, &c["aliascolnames"])?;
                s.lazy.remove(&name);
                s.cte_rows.insert(name.clone(), rows);
                s.ctes.insert(name, Rc::new(slots));
            }
        }
        if recursive {
            for item in list(&with["ctes"]) {
                self.resolve_cte(field(&item["CommonTableExpr"], "ctename"), s)?;
            }
        }
        Some(())
    }
    pub(super) fn resolve_cte(&mut self, name: &str, s: &Scope) -> Option<(Rc<Vec<Slot>>, Rows)> {
        let entry = s.lazy.get(name)?.clone();
        let (def, depth) = {
            let mut b = entry.borrow_mut();
            if b.resolving {
                b.referenced = true;
            }
            if b.resolving || b.done {
                return Some((b.slots.clone(), b.rows.clone()));
            }
            b.resolving = true;
            (b.definition.clone(), b.depth)
        };
        let mut outer = s.clone();
        outer.levels.truncate(depth);
        let cycle = &def["cycle_clause"];
        let mut mark = self.expr(&cycle["cycle_mark_value"], &outer)?;
        merge(&mut mark, self.expr(&cycle["cycle_mark_default"], &outer)?);
        entry.borrow_mut().mark = mark;
        let (slots, rows) = if let Some(sel) = def["ctequery"].get("SelectStmt") {
            if !matches!(field(sel, "op"), "" | "SETOP_NONE") {
                let mut local = outer.child();
                self.with(sel, &mut local)?;
                self.set_operation_anchor(sel, &local, Some(&entry))?
            } else {
                self.select_with_rows(sel, &outer)?
            }
        } else {
            (self.stmt_slots(&def["ctequery"], &outer)?, Rows::default())
        };
        bind(&entry, slots, &rows)?;
        let mut b = entry.borrow_mut();
        b.resolving = false;
        b.done = true;
        Some((b.slots.clone(), b.rows.clone()))
    }
    pub(super) fn recursive_anchor(
        &mut self,
        entry: &Entry,
        n: &Value,
        s: &Scope,
        slots: &mut [Slot],
        rows: &Rows,
    ) -> Option<()> {
        bind(entry, slots.to_vec(), rows)?;
        if n["op"] != "SETOP_UNION" {
            return Some(());
        }
        // The probe computes the fixed point of recursive column origins.
        // Only the final traversal emits SQL evidence or diagnostics.
        let mut discarded = super::Changes::default();
        std::mem::swap(self.changes, &mut discarded);
        let tables = self.tables.clone();
        let precise = self.precise.clone();
        let uncertain = self.uncertain.clone();
        let whole = self.whole_rows.clone();
        let result = (|| {
            loop {
                let (right, _) = self.select_with_rows(&n["rarg"], s)?;
                if !entry.borrow().referenced || slots.len() != right.len() {
                    break;
                }
                let mut changed = false;
                for (slot, source) in slots.iter_mut().zip(right) {
                    let len = slot.ids.len() + slot.whole.len();
                    merge(&mut slot.ids, source.ids);
                    merge(&mut slot.whole, source.whole);
                    changed |= slot.ids.len() + slot.whole.len() != len;
                }
                if !changed {
                    break;
                }
                bind(entry, slots.to_vec(), rows)?;
            }
            Some(())
        })();
        std::mem::swap(self.changes, &mut discarded);
        self.existing.discard(&discarded.edges);
        self.tables = tables;
        self.precise = precise;
        self.uncertain = uncertain;
        self.whole_rows = whole;
        result
    }
}
