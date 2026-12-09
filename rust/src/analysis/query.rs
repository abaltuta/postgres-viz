use super::{Changes, parser::Parser};
use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
#[path = "calls.rs"]
mod calls;
#[path = "cardinality.rs"]
mod cardinality;
pub(super) use calls::Catalog as CallCatalog;
#[path = "composite.rs"]
mod composite;
#[path = "predicate_query.rs"]
mod predicate_query;
pub(super) use predicate_query::whole_predicate;
#[path = "cte.rs"]
mod cte;
#[path = "dml.rs"]
mod dml;
#[path = "joins.rs"]
mod joins;
#[path = "pl_conflict.rs"]
mod pl_conflict;
#[path = "references.rs"]
mod references;
#[path = "select_expr.rs"]
mod select_expr;
#[path = "standard.rs"]
mod standard;
use cardinality::Rows;

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn names(v: &Value) -> Vec<&str> {
    list(v)
        .iter()
        .filter_map(|x| {
            x["String"]["sval"]
                .as_str()
                .or_else(|| x.get("A_Star").map(|_| "*"))
        })
        .collect()
}
fn merge(out: &mut Vec<String>, ids: Vec<String>) {
    for id in ids {
        if !out.contains(&id) {
            out.push(id);
        }
    }
}

#[derive(Clone, Default)]
struct Slot {
    name: String,
    ids: Vec<String>,
    shape: composite::Shape,
    whole: Vec<String>,
}
#[derive(Clone, Default)]
struct Range {
    schema: String,
    name: String,
    slots: Vec<Slot>,
    cardinality: Rows,
    unknown: bool,
    system: bool,
    row_type: String,
    qualified_only: bool,
    system_owner: String,
}
#[derive(Clone, Default)]
struct Scope {
    levels: Vec<Vec<Range>>,
    ctes: HashMap<String, Vec<Slot>>,
    cte_rows: HashMap<String, Rows>,
    windows: HashMap<String, Vec<String>>,
    lazy: HashMap<String, cte::Entry>,
}

impl Scope {
    fn child(&self) -> Self {
        let mut s = self.clone();
        s.levels.push(Vec::new());
        s
    }
    fn lookup(&self, parts: &[&str]) -> Option<Vec<String>> {
        let (&name, qualifier) = parts.split_last()?;
        for ranges in self.levels.iter().rev() {
            let mut matching = ranges.iter().filter(|r| match qualifier {
                [] => !r.qualified_only,
                [table] => r.name == *table,
                [schema, table] => r.schema == *schema && r.name == *table,
                _ => false,
            });
            let mut slots = matching
                .by_ref()
                .flat_map(|r| r.slots.iter())
                .filter(|s| s.name == name);
            if let Some(first) = slots.next() {
                return slots.next().is_none().then(|| first.ids.clone());
            }
            if qualifier.is_empty() && ranges.iter().any(|r| r.unknown) {
                return Some(Vec::new());
            }
            if !qualifier.is_empty()
                && ranges
                    .iter()
                    .any(|r| qualifier.last() == Some(&r.name.as_str()))
            {
                return None;
            }
        }
        None
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Routine,
    Standard,
    View,
}

struct Resolver<'a> {
    whole_events: Vec<String>,
    scalar_shapes: HashMap<i64, composite::Shape>,
    calls: calls::Catalog<'a>,
    predicate_rows: Option<predicate_query::Rows>,
    capture: &'a Capture,
    owner: &'a Value,
    mode: Mode,
    changes: &'a mut Changes,
    src: &'a str,
    offset: Option<usize>,
    tokens: Vec<[usize; 2]>,
    base: HashMap<&'a str, Vec<Slot>>,
    parents: HashMap<&'a str, &'a str>,
    catalog_deps: HashMap<&'a str, &'a str>,
    catalog_relations: HashSet<&'a str>,
    existing: HashSet<String>,
    tables: BTreeSet<(String, String)>,
    precise: HashSet<(String, String)>,
    uncertain: HashSet<String>,
    whole_rows: HashSet<String>,
}

impl<'a> Resolver<'a> {
    fn new(
        capture: &'a Capture,
        owner: &'a Value,
        mode: Mode,
        src: &'a str,
        parser: &mut Parser,
        changes: &'a mut Changes,
    ) -> Option<Self> {
        let def = field(owner, "definition");
        let offset = def.find(src).filter(|first| def.rfind(src) == Some(*first));
        let tokens = parser.scan(src)?;
        let calls = calls::Catalog::new(capture);
        let mut base: HashMap<_, Vec<Slot>> = HashMap::new();
        let mut parents = HashMap::new();
        for col in list(&capture.snapshot["columns"]) {
            let id = field(col, "id");
            let parent = field(col, "objectId");
            parents.insert(id, parent);
            let oid = calls.columns.get(id).copied().unwrap_or_default();
            base.entry(parent).or_default().push(Slot {
                name: field(col, "name").into(),
                ids: vec![id.into()],
                shape: composite::Shape {
                    oid: oid.into(),
                    fields: None,
                },
                ..Slot::default()
            });
        }
        let mut catalog_deps = HashMap::new();
        let mut catalog_relations = HashSet::new();
        let mut existing = HashSet::new();
        for edge in list(&capture.snapshot["relationships"])
            .iter()
            .chain(&changes.edges)
        {
            existing.insert(field(edge, "id").to_owned());
        }
        let kind = if mode == Mode::View {
            "selects"
        } else {
            "depends-on"
        };
        for e in list(&capture.snapshot["relationships"]) {
            if e["source"] == owner["id"] && e["kind"] == kind && e["provenance"] == "catalog" {
                let id = field(e, "target");
                catalog_deps.insert(id, field(e, "id"));
                catalog_relations.insert(*parents.get(id).unwrap_or(&id));
            }
        }
        Some(Self {
            whole_events: Vec::new(),
            scalar_shapes: HashMap::new(),
            predicate_rows: None,
            calls,
            capture,
            owner,
            mode,
            changes,
            src,
            offset,
            tokens,
            base,
            parents,
            catalog_deps,
            catalog_relations,
            existing,
            tables: BTreeSet::new(),
            precise: HashSet::new(),
            uncertain: HashSet::new(),
            whole_rows: HashSet::new(),
        })
    }
    fn id(&self) -> &str {
        field(self.owner, "id")
    }
    fn edge(&mut self, kind: &str, target: &str, origin: &str) -> String {
        let id = format!("{kind}|{}|{target}", self.id());
        if self.existing.insert(id.clone()) {
            self.changes.edges.push(
                json!({"id":id,"kind":kind,"source":self.id(),"target":target,"provenance":origin}),
            );
        }
        id
    }
    fn read_ids(&mut self, ids: &[String], node: &Value, parts: &[&str]) -> Option<()> {
        self.read_fields(ids, node, parts, false, false)
    }
    fn read_fields(
        &mut self,
        ids: &[String],
        node: &Value,
        parts: &[&str],
        whole: bool,
        parameter: bool,
    ) -> Option<()> {
        if self.predicate_rows.is_some() {
            return Some(());
        }
        if self.mode == Mode::View && whole {
            self.whole_events.extend(ids.iter().cloned());
        }
        for target in ids {
            let parent = *self.parents.get(target.as_str())?;
            let kind = if self.mode == Mode::View {
                "selects"
            } else {
                "reads"
            };
            let origin = if self.mode == Mode::Standard {
                let Some(origin) = standard::read(self, target, parent, whole, parameter) else {
                    continue;
                };
                origin
            } else {
                "parsed"
            };
            self.precise.insert((kind.into(), parent.into()));
            let edge = self.edge(kind, target, origin);
            if origin == "parsed" {
                self.proof(&edge, node, parts, false)?;
            }
        }
        Some(())
    }
    fn param(&self, parts: &[&str]) -> Option<Vec<String>> {
        let (param, field_name) = match parts {
            [name] => (*name, None),
            [name, col] if *name == field(self.owner, "name") => (*col, None),
            [name, col] => (*name, Some(*col)),
            _ => return None,
        };
        let i = calls::parameter_index(self.owner, param)?;
        if i >= list(&self.owner["argRelations"])
            .len()
            .max(list(&self.owner["argTypes"]).len())
        {
            return None;
        }
        let rel = calls::parameter_relation(self, i).unwrap_or_default();
        if rel.is_empty() {
            return field_name.is_none().then(Vec::new);
        }
        let cols = self.base.get(rel)?;
        if let Some(col) = field_name {
            return cols.iter().find(|c| c.name == col).map(|c| c.ids.clone());
        }
        Some(cols.iter().flat_map(|c| c.ids.clone()).collect())
    }
    fn call_walk(&mut self, v: &Value) -> Option<()> {
        if v["MultiAssignRef"]["colno"].as_i64().unwrap_or(0) > 1 {
            return Some(());
        }
        if let Some(n) = v.get("CallStmt") {
            let f = &n["funccall"];
            calls::resolve(self, f, None, true)?;
            return self.call_walk(&f["args"]);
        }
        if let Some(f) = v.get("FuncCall") {
            calls::resolve(self, f, None, false)?;
        }
        if let Some(arr) = v.as_array() {
            for x in arr {
                self.call_walk(x)?;
            }
        }
        if let Some(obj) = v.as_object() {
            let mut keys: Vec<_> = obj.keys().collect();
            keys.sort();
            for k in keys {
                self.call_walk(&obj[k])?;
            }
        }
        Some(())
    }
    fn expr(&mut self, v: &Value, s: &Scope) -> Option<Vec<String>> {
        if !v.is_object() && !v.is_array() {
            return Some(Vec::new());
        }
        if let Some(arr) = v.as_array() {
            let mut ids = Vec::new();
            for arg in arr {
                merge(&mut ids, self.expr(arg, s)?);
            }
            return Some(ids);
        }
        let o = v.as_object()?;
        let Some((tag, n)) = o.iter().next() else {
            return Some(Vec::new());
        };
        match tag.as_str() {
            "ColumnRef" => self.column(n, s),
            "ParamRef" => {
                let number = n["number"].as_u64()?;
                let param = format!("${number}");
                let ids = self.param(&[&param])?;
                self.read_fields(&ids, n, &[&param], true, true)?;
                Some(ids)
            }
            "FuncCall" => {
                if let Some(ids) = calls::single(self, n, s)? {
                    return Some(ids);
                }
                if self.mode != Mode::Standard {
                    calls::resolve(self, n, Some(s), false)?;
                }
                let mut ids = self.children(n, s)?;
                let window = &n["over"];
                if let Some(inherited) = window["name"]
                    .as_str()
                    .or(window["refname"].as_str())
                    .and_then(|k| s.windows.get(k))
                {
                    merge(&mut ids, inherited.clone());
                }
                Some(ids)
            }
            "TypeCast" | "CollateClause" | "NullTest" | "BooleanTest" => self.expr(&n["arg"], s),
            "A_Expr" => {
                let mut ids = self.expr(&n["lexpr"], s)?;
                merge(&mut ids, self.expr(&n["rexpr"], s)?);
                Some(ids)
            }
            "BoolExpr" | "CoalesceExpr" | "MinMaxExpr" => self.expr(&n["args"], s),
            "CaseExpr" => {
                let mut ids = self.expr(&n["arg"], s)?;
                for arm in list(&n["args"]) {
                    merge(&mut ids, self.expr(&arm["CaseWhen"]["expr"], s)?);
                }
                merge(&mut ids, self.expr(&n["defresult"], s)?);
                for arm in list(&n["args"]) {
                    merge(&mut ids, self.expr(&arm["CaseWhen"]["result"], s)?);
                }
                Some(ids)
            }
            "A_ArrayExpr" => self.expr(&n["elements"], s),
            "RowExpr" => self.expr(&n["args"], s),
            "NamedArgExpr" => self.expr(&n["arg"], s),
            "SelectStmt" => Some(
                self.select(n, s)?
                    .into_iter()
                    .flat_map(|slot| slot.ids)
                    .collect(),
            ),
            "A_Indirection" => self.indirection(n, s),
            "A_Const" | "SQLValueFunction" | "SetToDefault" => Some(Vec::new()),
            "SubLink"
                if matches!(
                    field(n, "subLinkType"),
                    "EXISTS_SUBLINK" | "EXPR_SUBLINK" | "ARRAY_SUBLINK"
                ) =>
            {
                cardinality::sublink(self, n, s)
            }
            "SubLink" => self.children(n, s),
            _ => self.children(v, s),
        }
    }
    fn children(&mut self, v: &Value, s: &Scope) -> Option<Vec<String>> {
        let mut ids = Vec::new();
        let mut keys: Vec<_> = v.as_object()?.keys().collect();
        keys.sort();
        for key in keys {
            let child = &v[key];
            if child.is_object() || child.is_array() {
                merge(&mut ids, self.expr(child, s)?);
            }
        }
        Some(ids)
    }
    fn range(&mut self, item: &Value, s: &mut Scope) -> Option<()> {
        let (tag, n) = item.as_object()?.iter().next()?;
        let mut binding = match tag.as_str() {
            "RangeVar" => {
                let name = field(n, "relname");
                let schema = field(n, "schemaname");
                if schema.is_empty() && s.lazy.contains_key(name) {
                    let (slots, cardinality) = self.resolve_cte(name, s)?;
                    Range {
                        name: name.into(),
                        slots,
                        cardinality,
                        row_type: "2249".into(),
                        ..Range::default()
                    }
                } else if let Some(cte) = s.ctes.get(name).filter(|_| schema.is_empty()) {
                    Range {
                        name: name.into(),
                        slots: cte.clone(),
                        cardinality: s.cte_rows.get(name).cloned().unwrap_or_default(),
                        row_type: "2249".into(),
                        ..Range::default()
                    }
                } else {
                    let obj = self.relation(name, schema).filter(|o| {
                        self.mode != Mode::Standard
                            || self.catalog_relations.contains(field(o, "id"))
                    });
                    let id = obj.map_or("", |o| field(o, "id"));
                    if self.mode != Mode::View && !id.is_empty() {
                        self.tables.insert(("reads".into(), id.into()));
                    }
                    Range {
                        schema: obj.map_or("", |o| field(o, "schema")).into(),
                        name: name.into(),
                        slots: self.base.get(id).cloned().unwrap_or_default(),
                        unknown: obj.is_none(),
                        row_type: self
                            .calls
                            .relation_types
                            .get(id)
                            .copied()
                            .unwrap_or_default()
                            .into(),
                        system: obj.is_some_and(|o| {
                            matches!(field(o, "kind"), "table" | "foreign" | "matview")
                        }),
                        ..Range::default()
                    }
                }
            }
            "RangeSubselect" => {
                let mut visible = s.clone();
                if n["lateral"] != true {
                    visible.levels.last_mut()?.clear();
                }
                let (slots, cardinality) =
                    self.select_with_rows(&n["subquery"]["SelectStmt"], &visible)?;
                Range {
                    slots,
                    cardinality,
                    ..Range::default()
                }
            }
            "RangeFunction" => cardinality::range_function(self, n, s)?,
            "JsonTable" => cardinality::json_table(self, n, s)?,
            "RangeTableFunc" => cardinality::xml_table(self, n, s)?,
            "RangeTableSample" => {
                let mut ids = self.expr(&n["args"], s)?;
                merge(&mut ids, self.expr(&n["repeatable"], s)?);
                self.range(&n["relation"], s)?;
                let rows = &mut s.levels.last_mut()?.last_mut()?.cardinality;
                merge(&mut rows.existence, ids.clone());
                merge(&mut rows.count, ids);
                return Some(());
            }
            "JoinExpr" => return self.join(n, s),
            _ => return None,
        };
        if let Some(alias) = n.get("alias") {
            binding.name = field(alias, "aliasname").into();
            binding.schema.clear();
            rename(&mut binding.slots, &alias["colnames"])?;
        }
        s.levels.last_mut()?.push(binding);
        Some(())
    }
    fn select(&mut self, n: &Value, parent: &Scope) -> Option<Vec<Slot>> {
        self.select_with_rows(n, parent).map(|(slots, _)| slots)
    }
    fn select_with_rows(&mut self, n: &Value, parent: &Scope) -> Option<(Vec<Slot>, Rows)> {
        if !n.is_object() {
            return None;
        }
        let mut s = parent.child();
        self.with(n, &mut s)?;
        if !matches!(field(n, "op"), "" | "SETOP_NONE") {
            return self.set_operation(n, &s);
        }
        if let Some(values) = n.get("valuesLists") {
            let mut out: Vec<Slot> = Vec::new();
            for (i, row) in list(values).iter().enumerate() {
                for (j, v) in list(&row["List"]["items"]).iter().enumerate() {
                    let before = self.whole_events.len();
                    let ids = self.expr(v, &s)?;
                    let whole = ids
                        .iter()
                        .filter(|id| self.whole_events[before..].contains(id))
                        .cloned()
                        .collect();
                    let shape = composite::shape(self, v, &s);
                    if i == 0 {
                        out.push(Slot {
                            name: format!("column{}", j + 1),
                            ids,
                            shape,
                            whole,
                        });
                    } else {
                        let slot = out.get_mut(j)?;
                        merge(&mut slot.ids, ids);
                        merge(&mut slot.whole, whole);
                        slot.shape = composite::merge_types(self, &slot.shape, &shape);
                    }
                }
            }
            return Some((out, Rows::default()));
        }
        for item in list(&n["fromClause"]) {
            self.range(item, &mut s)?;
        }
        for item in list(&n["windowClause"]) {
            let w = &item["WindowDef"];
            let mut ids = s
                .windows
                .get(field(w, "refname"))
                .cloned()
                .unwrap_or_default();
            merge(&mut ids, self.children(w, &s)?);
            s.windows.insert(field(w, "name").into(), ids);
        }
        let slots = self.outputs(&n["targetList"], &s)?;
        self.expr(&n["whereClause"], &s)?;
        let having = self.expr(&n["havingClause"], &s)?;
        let mut group_ids = Vec::new();
        for item in list(&n["groupClause"]) {
            merge(&mut group_ids, self.clause(item, &s, &slots, true)?);
        }
        let (limit, sort_ids) = self.tail(n, &s, &slots)?;
        let mut distinct = Vec::new();
        for item in list(&n["distinctClause"]) {
            merge(&mut distinct, self.clause(item, &s, &slots, false)?);
        }
        let clauses = cardinality::Clauses {
            having,
            group: group_ids,
            limit,
            sort: sort_ids,
            distinct,
        };
        let rows = cardinality::finalize(self, n, &s, &slots, clauses)?;
        Some((slots, rows))
    }
    fn outputs(&mut self, v: &Value, s: &Scope) -> Option<Vec<Slot>> {
        let mut slots = Vec::new();
        for t in list(v) {
            let r = &t["ResTarget"];
            let v = &r["val"];
            let parts = names(&v["ColumnRef"]["fields"]);
            if parts.last() == Some(&"*") {
                slots.extend(self.expand_star(&v["ColumnRef"], s)?);
                continue;
            }
            let mut operand = v;
            while let Some(col) = operand.get("CollateClause") {
                operand = &col["arg"];
            }
            if operand["SubLink"]["subLinkType"] == "EXPR_SUBLINK" {
                let projected = self.select(&operand["SubLink"]["subselect"]["SelectStmt"], s)?;
                let [slot] = projected.as_slice() else {
                    return None;
                };
                slots.push(Slot {
                    name: r["name"].as_str().unwrap_or(&slot.name).into(),
                    ..slot.clone()
                });
                continue;
            }
            let before = self.whole_events.len();
            let ids = self.expr(v, s)?;
            let whole = ids
                .iter()
                .filter(|id| self.whole_events[before..].contains(id))
                .cloned()
                .collect();
            slots.push(Slot {
                name: r["name"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| select_expr::label(v)),
                ids,
                whole,
                shape: composite::shape(self, v, s),
            });
        }
        Some(slots)
    }
    fn finish(&mut self) {
        for (kind, table) in std::mem::take(&mut self.tables) {
            if kind == "reads" && self.uncertain.contains(&table) {
                self.edge(&kind, &table, "fallback");
                continue;
            }
            if self.precise.contains(&(kind.clone(), table.clone()))
                && !standard::keep_table(self, &kind, &table)
            {
                continue;
            }
            let origin = if self.mode == Mode::Standard {
                let Some(origin) = standard::origin(self, &table) else {
                    continue;
                };
                origin
            } else {
                "parsed"
            };
            self.edge(&kind, &table, origin);
        }
    }
}
fn rename(slots: &mut [Slot], v: &Value) -> Option<()> {
    let aliases = names(v);
    if aliases.len() > slots.len() {
        return None;
    }
    for (slot, name) in slots.iter_mut().zip(aliases) {
        slot.name = name.into();
    }
    Some(())
}
pub(super) fn standard(
    c: &Capture,
    p: &mut Parser,
    r: &Value,
    changes: &mut Changes,
) -> Option<()> {
    let src = field(r, "definition");
    let tree = p.sql(src)?;
    let mut a = Resolver::new(c, r, Mode::Standard, src, p, changes)?;
    for stmt in list(&tree["stmts"]) {
        let body = stmt["stmt"]["CreateFunctionStmt"].get("sql_body")?;
        a.call_walk(body)?;
        if !a.catalog_deps.is_empty() || list(&r["argRelations"]).iter().any(|r| r != "") {
            a.statement(body)?;
        }
    }
    a.finish();
    Some(())
}
pub(super) fn routine(c: &Capture, p: &mut Parser, r: &Value, changes: &mut Changes) -> Option<()> {
    let src = field(r, "body");
    let tree = p.sql(src)?;
    let mut a = Resolver::new(c, r, Mode::Routine, src, p, changes)?;
    for stmt in list(&tree["stmts"]) {
        a.statement(&stmt["stmt"])?;
    }
    a.finish();
    Some(())
}
pub(super) fn views(c: &Capture, p: &mut Parser, changes: &mut Changes) -> Option<()> {
    for def in list(&c.snapshot["definitions"]) {
        view(c, p, changes, def)?;
    }
    Some(())
}
pub(super) fn view(c: &Capture, p: &mut Parser, changes: &mut Changes, def: &Value) -> Option<()> {
    let owner = field(def, "ownerId");
    let sql = field(def, "sql");
    let object = list(&c.snapshot["objects"])
        .iter()
        .find(|v| v["id"] == owner)?;
    match field(object, "kind") {
        "view" | "matview" => {}
        _ => return Some(()),
    }
    let tree = p.sql(sql)?;
    let [stmt] = list(&tree["stmts"]) else {
        return None;
    };
    let r = json!({"id":owner,"schema":object["schema"],"name":object["name"],"language":"sql","definition":sql});
    let mut a = Resolver::new(c, &r, Mode::View, sql, p, changes)?;
    let slots = a.select(&stmt["stmt"]["SelectStmt"], &Scope::default())?;
    let outputs = a.base.get(owner).map(Vec::as_slice).unwrap_or_default();
    if slots.len() != outputs.len()
        || list(&c.snapshot["columns"])
            .iter()
            .filter(|col| col["objectId"] == owner)
            .enumerate()
            .any(|(i, col)| col["position"].as_u64() != Some((i + 1) as u64))
    {
        return Some(());
    }
    for (col, slot) in outputs.iter().zip(slots) {
        let source = &col.ids[0];
        for target in slot.ids {
            let corroborated = a.catalog_deps.contains_key(target.as_str())
                || slot.whole.contains(&target)
                    && a.parents
                        .get(target.as_str())
                        .is_some_and(|parent| a.catalog_relations.contains(parent));
            if source == &target || !corroborated {
                continue;
            }
            let id = format!("selects|{source}|{target}");
            if a.existing.insert(id.clone()) {
                a.changes.edges.push(json!({"id":id,"kind":"selects","source":source,"target":target,"provenance":"parsed"}));
            }
        }
    }
    Some(())
}

#[test]
#[ignore = "set PGVIZ_ORACLE_DIR to captures and Go snapshots from the same live server"]
fn replay_native_sql_owners() {
    let dir = std::path::PathBuf::from(std::env::var("PGVIZ_ORACLE_DIR").unwrap());
    let mut failures = Vec::new();
    for db in ["simple", "commerce", "routines", "regression"] {
        let input: Value =
            serde_json::from_slice(&std::fs::read(dir.join(format!("{db}.input.json"))).unwrap())
                .unwrap();
        let oracle: Value =
            serde_json::from_slice(&std::fs::read(dir.join(format!("{db}.go.json"))).unwrap())
                .unwrap();
        let c = Capture {
            deferred: Default::default(),
            snapshot: input[0].clone(),
            version: input[1].as_i64().unwrap() as i32,
            metadata: serde_json::from_value(input[2].clone()).unwrap(),
        };
        for (_, r) in c
            .metadata
            .iter()
            .filter(|(k, r)| k == "routine" && r["language"] == "sql")
        {
            let mut changes = Changes::default();
            let mut p = Parser::new();
            let res = if r["hasSQLBody"] == true {
                standard(&c, &mut p, r, &mut changes)
            } else {
                routine(&c, &mut p, r, &mut changes)
            };
            if res.is_none() {
                failures.push(format!("{db} {} unsupported", r["name"]));
                continue;
            }
            let proofs: Vec<_> = list(&oracle["evidence"])
                .iter()
                .filter(|v| {
                    v["ownerId"] == r["id"] && v["provenance"] == "parsed" && v["snippet"] != ""
                })
                .cloned()
                .collect();
            let drop_id = |mut v: Value| {
                v.as_object_mut().unwrap().remove("id");
                v
            };
            if changes
                .proofs
                .into_iter()
                .map(drop_id)
                .ne(proofs.into_iter().map(drop_id))
            {
                failures.push(format!("{db} {} evidence", r["name"]));
            }
        }
        let mut changes = Changes::default();
        let mut p = Parser::new();
        if views(&c, &mut p, &mut changes).is_none() {
            failures.push(format!("{db} unsupported views"));
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn quantified_subquery_reads_inner_then_outer_columns() {
    let sql = "SELECT outer_row.n = ANY (SELECT inner_row.n FROM s.t inner_row) FROM s.t outer_row";
    let owner = json!({"id":"f","name":"f","language":"sql","definition":sql,"body":sql});
    let capture = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: Vec::new(),
        snapshot: json!({"objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
        "columns":[{"id":"col","objectId":"t","name":"n","position":1}],"relationships":[]}),
    };
    let mut changes = Changes::default();
    routine(&capture, &mut Parser::new(), &owner, &mut changes).unwrap();
    let spans: Vec<_> = changes
        .proofs
        .iter()
        .map(|p| {
            let start = p["start"].as_u64().unwrap() as usize;
            let end = p["end"].as_u64().unwrap() as usize;
            &sql[start..end]
        })
        .collect();
    assert_eq!(spans, ["inner_row.n", "outer_row.n"]);
}

#[test]
fn standard_classifies_catalog_reads_and_preserves_call_proof_order() {
    use serde_json::json;
    let def = "CREATE FUNCTION s.f(bigint) RETURNS bigint LANGUAGE SQL RETURN (SELECT s.g(t.n) FROM s.t t WHERE t.id = $1)";
    let r = json!({"id":"f","schema":"s","name":"f","hasSQLBody":true,"language":"sql","definition":def,"argRelations":[""],"argTypes":["20"],"inputCount":1});
    let g = json!({"id":"g","name":"g","schema":"s","kind":"f","inputCount":1,"inputTypes":"20","visible":false});
    let capture = Capture {
        deferred: Default::default(),
        version: 160000,
        metadata: vec![("routine".into(), r.clone()), ("routine".into(), g)],
        snapshot: json!({"objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
    "columns":[{"id":"cn","name":"n","objectId":"t","position":1},{"id":"ci","name":"id","objectId":"t","position":2}],
    "relationships":[{"id":"calls|f|g","kind":"calls","source":"f","target":"g","provenance":"catalog"},
    {"id":"dep_cn","kind":"depends-on","source":"f","target":"cn","provenance":"catalog"},{"id":"dep_ci","kind":"depends-on","source":"f","target":"ci","provenance":"catalog"}]}),
    };
    let mut changes = Changes::default();
    standard(&capture, &mut Parser::new(), &r, &mut changes).unwrap();
    assert_eq!(changes.proofs.len(), 1);
    assert_eq!(changes.proofs[0]["relationshipId"], "calls|f|g");
    assert_eq!(changes.removed.len(), 2);
    assert_eq!(
        changes
            .edges
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["reads|f|cn", "reads|f|ci"]
    );
}
