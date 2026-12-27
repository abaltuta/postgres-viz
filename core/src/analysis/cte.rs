use super::{ResolvedColumn, Resolver, Rows, Scope, field, list, merge, names, rename};
use serde_json::Value;
use std::{cell::RefCell, rc::Rc, sync::Arc};

pub(super) type Entry = Rc<RefCell<Binding>>;
pub(super) struct Binding {
    definition: Rc<Value>,
    depth: usize,
    resolving: bool,
    done: bool,
    referenced: bool,
    columns: Arc<Vec<ResolvedColumn>>,
    rows: Rows,
    mark: Vec<String>,
}

fn bind(entry: &Entry, mut columns: Vec<ResolvedColumn>, rows: &Rows) -> Option<()> {
    let mut entry = entry.borrow_mut();
    let c = &entry.definition;
    rename(&mut columns, &c["aliascolnames"])?;
    let key = |items: &Value| {
        let mut ids = Vec::new();
        for name in names(items) {
            let mut matches = columns.iter().filter(|s| s.name == name);
            if let Some(first) = matches.next()
                && matches.next().is_none()
            {
                merge(&mut ids, first.source_ids.clone());
            }
        }
        ids
    };
    let search = &c["search_clause"];
    let cycle = &c["cycle_clause"];
    let mut generated = Vec::new();
    if !search.is_null() {
        generated.push(ResolvedColumn {
            name: field(search, "search_seq_column").into(),
            source_ids: key(&search["search_col_list"]),
            ..ResolvedColumn::default()
        });
    }
    if !cycle.is_null() {
        let path = key(&cycle["cycle_col_list"]);
        let mut mark = path.clone();
        merge(&mut mark, entry.mark.clone());
        generated.push(ResolvedColumn {
            name: field(cycle, "cycle_mark_column").into(),
            source_ids: mark,
            ..ResolvedColumn::default()
        });
        generated.push(ResolvedColumn {
            name: field(cycle, "cycle_path_column").into(),
            source_ids: path,
            ..ResolvedColumn::default()
        });
    }
    columns.extend(generated);
    entry.columns = Arc::new(columns);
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
                s.lazy.insert(
                    name,
                    Rc::new(RefCell::new(Binding {
                        definition: Rc::new(c.clone()),
                        depth: s.levels.len(),
                        resolving: false,
                        done: false,
                        referenced: false,
                        columns: Arc::default(),
                        rows: Rows::default(),
                        mark: Vec::new(),
                    })),
                );
            } else {
                let (mut columns, rows) = if let Some(q) = c["ctequery"].get("SelectStmt") {
                    self.select_with_rows(q, s)?
                } else {
                    (self.stmt_columns(&c["ctequery"], s)?, Rows::default())
                };
                rename(&mut columns, &c["aliascolnames"])?;
                s.lazy.remove(&name);
                s.ctes.insert(name, (Arc::new(columns), rows));
            }
        }
        if recursive {
            for item in list(&with["ctes"]) {
                self.resolve_cte(field(&item["CommonTableExpr"], "ctename"), s)?;
            }
        }
        Some(())
    }
    pub(super) fn resolve_cte(
        &mut self,
        name: &str,
        s: &Scope,
    ) -> Option<(Arc<Vec<ResolvedColumn>>, Rows)> {
        let entry = s.lazy.get(name)?.clone();
        let (def, depth) = {
            let mut b = entry.borrow_mut();
            if b.resolving {
                b.referenced = true;
            }
            if b.resolving || b.done {
                return Some((b.columns.clone(), b.rows.clone()));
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
        let (columns, rows) = if let Some(sel) = def["ctequery"].get("SelectStmt") {
            if !matches!(field(sel, "op"), "" | "SETOP_NONE") {
                let mut local = outer.child();
                self.with(sel, &mut local)?;
                self.set_operation_anchor(sel, &local, Some(&entry))?
            } else {
                self.select_with_rows(sel, &outer)?
            }
        } else {
            (
                self.stmt_columns(&def["ctequery"], &outer)?,
                Rows::default(),
            )
        };
        bind(&entry, columns, &rows)?;
        let mut b = entry.borrow_mut();
        b.resolving = false;
        b.done = true;
        Some((b.columns.clone(), b.rows.clone()))
    }
    pub(super) fn recursive_anchor(
        &mut self,
        entry: &Entry,
        n: &Value,
        s: &Scope,
        columns: &mut [ResolvedColumn],
        rows: &Rows,
    ) -> Option<()> {
        bind(entry, columns.to_vec(), rows)?;
        if n["op"] != "SETOP_UNION" {
            return Some(());
        }
        // The probe computes the fixed point of recursive column origins.
        // Only the final traversal emits SQL evidence or diagnostics.
        let mut discarded = super::AnalysisResult::default();
        std::mem::swap(self.result, &mut discarded);
        let tables = self.tables.clone();
        let precise = self.precise.clone();
        let uncertain = self.uncertain.clone();
        let whole = self.whole_rows.clone();
        let result = (|| {
            loop {
                let (right, _) = self.select_with_rows(&n["rarg"], s)?;
                if !entry.borrow().referenced || columns.len() != right.len() {
                    break;
                }
                let mut changed = false;
                for (column, source) in columns.iter_mut().zip(right) {
                    let len = column.source_ids.len() + column.whole.len();
                    merge(&mut column.source_ids, source.source_ids);
                    merge(&mut column.whole, source.whole);
                    changed |= column.source_ids.len() + column.whole.len() != len;
                }
                if !changed {
                    break;
                }
                bind(entry, columns.to_vec(), rows)?;
            }
            Some(())
        })();
        std::mem::swap(self.result, &mut discarded);
        for edge in discarded.edges {
            self.existing.remove(field(&edge, "id"));
        }
        self.tables = tables;
        self.precise = precise;
        self.uncertain = uncertain;
        self.whole_rows = whole;
        result
    }
}
