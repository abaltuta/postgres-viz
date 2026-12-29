use super::{
    Mode, ResolvedColumn, Resolver, RowSource, Scope, calls, field, list, names, standard,
};
use serde_json::Value;

impl Resolver<'_, '_> {
    fn table_use(&mut self, kind: &str, id: &str) {
        if !id.is_empty() && self.mode != Mode::View {
            self.tables.insert((kind.into(), id.into()));
        }
    }
    fn write_column(&mut self, kind: &str, rel: &str, id: &str, at: Option<&Value>) -> Option<()> {
        let Some(origin) = standard::origin(self, id) else {
            return Some(());
        };
        self.precise.insert((kind.into(), rel.into()));
        let edge = self.edge(kind, id, origin);
        if let Some(r) = at {
            self.proof(edge, r, &[field(r, "name")], false)?;
        }
        Some(())
    }
    fn targets(
        &mut self,
        kind: &str,
        rel: &str,
        cols: &[ResolvedColumn],
        list_value: &Value,
    ) -> Option<()> {
        self.table_use(kind, rel);
        for item in list(list_value) {
            let t = &item["ResTarget"];
            let name = field(t, "name");
            if let Some(col) = cols.iter().find(|x| x.name == name) {
                for id in &col.source_ids {
                    self.write_column(kind, rel, id, Some(t))?;
                }
            }
        }
        Some(())
    }
    fn inserts(
        &mut self,
        rel: &str,
        cols: &[ResolvedColumn],
        targets: &Value,
        width: usize,
    ) -> Option<()> {
        if !list(targets).is_empty() {
            return self.targets("inserts", rel, cols, targets);
        }
        if rel.is_empty() {
            return Some(());
        }
        if width == 0 || width > cols.len() {
            if let Some(origin) = standard::origin(self, rel) {
                self.edge("inserts", rel, origin);
            }
            return Some(());
        }
        for col in &cols[..width] {
            self.write_column("inserts", rel, col.source_ids.first()?, None)?;
        }
        Some(())
    }
    fn conflict(&mut self, n: &Value, s: &Scope, target: &RowSource, rel: &str) -> Option<()> {
        let infer = &n["infer"];
        if let Some(name) = infer["conname"].as_str() {
            let mut ids = Vec::new();
            let objects = &self.catalog.relations().by_id;
            for e in list(&self.catalog.capture.snapshot["relationships"]) {
                if !matches!(field(e, "kind"), "reads" | "constrains") {
                    continue;
                }
                let Some(&k) = e["source"].as_str().and_then(|id| objects.get(id)) else {
                    continue;
                };
                if k["kind"] != "constraint" || k["parentId"] != rel || k["name"] != name {
                    continue;
                }
                let detail = field(k, "detail");
                if detail.starts_with("EXCLUDE ")
                    || e["kind"] == "constrains"
                        && (detail.starts_with("PRIMARY KEY ") || detail.starts_with("UNIQUE "))
                {
                    ids.push(field(e, "target").to_owned());
                }
            }
            self.read_ids(&ids, &serde_json::json!({"location":-1}), &[])?;
        }
        for item in list(&infer["indexElems"]) {
            let e = &item["IndexElem"];
            if let Some(column) = target.columns.iter().find(|c| c.name == field(e, "name")) {
                let loc = serde_json::json!({"location":e["location"].as_i64().unwrap_or(-1)});
                self.read_ids(&column.source_ids, &loc, &[&column.name])?;
            }
        }
        if !list(&n["targetList"]).is_empty() {
            self.targets("updates", rel, &target.columns, &n["targetList"])?;
        }
        self.expr(infer, s)?;
        let mut cs = s.clone();
        let mut excluded = target.clone();
        excluded.name = "excluded".into();
        excluded.schema.clear();
        excluded.system = false;
        excluded.system_owner.clear();
        excluded.qualified_only = n["action"] != "ONCONFLICT_SELECT";
        if !excluded.qualified_only {
            self.table_use("reads", rel);
        }
        cs.levels.last_mut()?.push(excluded);
        self.expr(&n["targetList"], &cs)?;
        self.expr(&n["whereClause"], &cs)?;
        Some(())
    }
    pub(super) fn stmt_columns(
        &mut self,
        v: &Value,
        parent: &Scope,
    ) -> Option<Vec<ResolvedColumn>> {
        let Some((tag, n)) = v.as_object().and_then(|o| o.iter().next()) else {
            return Some(Vec::new());
        };
        if tag == "SelectStmt" {
            return self.select(n, parent);
        }
        let rv = &n["relation"];
        let name = field(rv, "relname");
        let obj = if name.is_empty() {
            None
        } else {
            self.relation(name, field(rv, "schemaname"))
        }
        .filter(|&o| {
            self.mode != Mode::Standard || self.catalog_relations.contains(field(o, "id"))
        });
        let rel = obj.map_or("", |o| field(o, "id"));
        let base = RowSource {
            name: rv["alias"]["aliasname"].as_str().unwrap_or(name).into(),
            schema: if rv["alias"].is_null() {
                obj.map_or("", |o| field(o, "schema")).into()
            } else {
                "".into()
            },
            columns: self
                .catalog
                .resolved_columns(rel)
                .cloned()
                .unwrap_or_default(),
            system: obj
                .is_some_and(|o| matches!(field(o, "kind"), "table" | "matview" | "foreign")),
            unknown: obj.is_none(),
            system_owner: rel.into(),
            row_type: self
                .calls
                .relation_types
                .get(rel)
                .copied()
                .unwrap_or_default()
                .into(),
            ..RowSource::default()
        };
        let mut s = parent.child();
        self.with(n, &mut s)?;
        match tag.as_str() {
            "InsertStmt" => {
                let source = self.stmt_columns(&n["selectStmt"], &s)?;
                self.inserts(rel, &base.columns, &n["cols"], source.len())?;
                self.expr(&n["cols"], &s)?;
                s.levels.last_mut()?.push(base.clone());
                if let Some(c) = n.get("onConflictClause") {
                    self.conflict(c, &s, &base, rel)?;
                }
            }
            "UpdateStmt" | "DeleteStmt" | "MergeStmt" => {
                s.levels.last_mut()?.push(base.clone());
                for f in list(&n["fromClause"]).iter().chain(list(&n["usingClause"])) {
                    self.row_source(f, &mut s)?;
                }
                match tag.as_str() {
                    "UpdateStmt" => {
                        self.targets("updates", rel, &base.columns, &n["targetList"])?;
                        self.expr(&n["targetList"], &s)?;
                    }
                    "DeleteStmt" => self.table_use("deletes", rel),
                    _ => {
                        let split = s.levels.last()?.len();
                        self.row_source(&n["sourceRelation"], &mut s)?;
                        self.expr(&n["joinCondition"], &s)?;
                        for item in list(&n["mergeWhenClauses"]) {
                            let w = &item["MergeWhenClause"];
                            let mut arm = s.clone();
                            let row_sources = arm.levels.last_mut()?;
                            match field(w, "matchKind") {
                                "MERGE_WHEN_NOT_MATCHED_BY_SOURCE" => row_sources.truncate(split),
                                "MERGE_WHEN_NOT_MATCHED_BY_TARGET" => {
                                    row_sources.drain(..split);
                                }
                                _ => {}
                            }
                            match field(w, "commandType") {
                                "CMD_INSERT" if list(&w["targetList"]).is_empty() => {
                                    self.expr(&w["condition"], &arm)?;
                                    self.expr(&w["values"], &arm)?;
                                    self.inserts(
                                        rel,
                                        &base.columns,
                                        &Value::Null,
                                        list(&w["values"]).len(),
                                    )?;
                                    continue;
                                }
                                "CMD_INSERT" => {
                                    self.targets("inserts", rel, &base.columns, &w["targetList"])?
                                }
                                "CMD_UPDATE" => {
                                    self.targets("updates", rel, &base.columns, &w["targetList"])?
                                }
                                "CMD_DELETE" => self.table_use("deletes", rel),
                                _ => {}
                            }
                            self.children(w, &arm)?;
                        }
                    }
                }
                self.expr(&n["whereClause"], &s)?;
            }
            "RefreshMatViewStmt" => self.table_use("writes", rel),
            "TruncateStmt" => {
                for item in list(&n["relations"]) {
                    let t = &item["RangeVar"];
                    if let Some(obj) = self.relation(field(t, "relname"), field(t, "schemaname")) {
                        self.table_use("deletes", field(obj, "id"));
                    }
                }
            }
            "CopyStmt" => {
                let kind = if n["is_from"] == true {
                    "inserts"
                } else {
                    "reads"
                };
                self.table_use(kind, rel);
                for name in names(&n["attlist"]) {
                    if let Some(column) = base.columns.iter().find(|c| c.name == name) {
                        for id in &column.source_ids {
                            self.write_column(kind, rel, id, None)?;
                        }
                    }
                }
                if !name.is_empty() {
                    s.levels.last_mut()?.push(base.clone());
                }
                self.expr(&n["whereClause"], &s)?;
                self.expr(&n["query"], &s)?;
            }
            "CallStmt" => {
                let f = &n["funccall"];
                if self.mode != Mode::Standard {
                    calls::resolve(self, f, Some(&s), true)?;
                }
                self.expr(&f["args"], &s)?;
            }
            _ => {
                self.children(n, &s)?;
            }
        }
        let returning = &n["returningClause"];
        if !list(&returning["exprs"]).is_empty() && self.catalog.capture.version >= 180000 {
            let aliases = super::super::parser::returning_aliases(returning)?;
            for (role, alias) in ["old", "new"].into_iter().zip(aliases) {
                if alias.is_some() || !s.levels.iter().flatten().any(|r| r.name == role) {
                    let mut r = base.clone();
                    r.name = alias.unwrap_or(role).into();
                    r.schema.clear();
                    r.qualified_only = true;
                    s.levels.last_mut()?.push(r);
                }
            }
        }
        self.outputs(&returning["exprs"], &s)
    }
    pub(super) fn statement(&mut self, v: &Value) -> Option<()> {
        if let Some(block) = v.get("List") {
            for item in list(&block["items"]) {
                self.statement(item)?;
            }
        } else {
            self.stmt_columns(v, &Scope::default())?;
        }
        Some(())
    }
}
