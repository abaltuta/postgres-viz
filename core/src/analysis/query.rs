use super::{AnalysisResult, evidence::EvidenceSource, field, list, oid, parser::Parser};
use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};
#[path = "calls.rs"]
mod calls;
#[path = "cardinality.rs"]
mod cardinality;
#[path = "composite.rs"]
mod composite;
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

pub(super) fn search_path(owner: &Value) -> Option<Vec<&str>> {
    let mut schemas: Vec<_> = owner["searchPath"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    if !schemas.contains(&"pg_catalog") {
        schemas.insert(0, "pg_catalog");
    }
    Some(schemas)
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
struct ResolvedColumn {
    name: String,
    source_ids: Vec<String>,
    shape: composite::Shape,
    whole: Vec<String>,
}
#[derive(Clone, Default)]
struct RowSource {
    schema: String,
    name: String,
    columns: Arc<Vec<ResolvedColumn>>,
    cardinality: Rows,
    unknown: bool,
    system: bool,
    row_type: String,
    qualified_only: bool,
    system_owner: String,
}

impl RowSource {
    fn matches_qualifier(&self, qualifier: &[&str]) -> bool {
        match qualifier {
            [table] => self.name == *table,
            [schema, table] => self.schema == *schema && self.name == *table,
            _ => false,
        }
    }
}

enum ColumnMatch<'a> {
    Known(&'a ResolvedColumn),
    Unknown,
}

fn resolve_column<'a>(
    levels: impl IntoIterator<Item = &'a Vec<RowSource>>,
    parts: &[&str],
) -> Option<ColumnMatch<'a>> {
    let (&name, qualifier) = parts.split_last()?;
    for level in levels {
        let mut columns = level
            .iter()
            .filter(|r| match qualifier {
                [] => !r.qualified_only,
                _ => r.matches_qualifier(qualifier),
            })
            .flat_map(|r| r.columns.iter())
            .filter(|c| c.name == name);
        if let Some(first) = columns.next() {
            return columns
                .next()
                .is_none()
                .then_some(ColumnMatch::Known(first));
        }
        if qualifier.is_empty() {
            if level.iter().any(|r| r.unknown) {
                return Some(ColumnMatch::Unknown);
            }
        } else if level.iter().any(|r| r.matches_qualifier(qualifier)) {
            // A matching qualifier hides outer bindings even if the column is missing.
            return None;
        }
    }
    None
}

#[derive(Clone, Default)]
struct Scope {
    levels: Vec<Vec<RowSource>>,
    ctes: HashMap<String, cte::Cte>,
    windows: HashMap<String, Vec<String>>,
}

impl Scope {
    fn child(&self) -> Self {
        let mut s = self.clone();
        s.levels.push(Vec::new());
        s
    }
    fn column(&self, parts: &[&str]) -> Option<ColumnMatch<'_>> {
        resolve_column(self.levels.iter().rev(), parts)
    }
    fn qualified_sources(&self, qualifier: &[&str]) -> Vec<&RowSource> {
        if qualifier.is_empty() {
            return Vec::new();
        }
        for level in self.levels.iter().rev() {
            let matches: Vec<_> = level
                .iter()
                .filter(|r| r.matches_qualifier(qualifier))
                .collect();
            if !matches.is_empty() {
                return matches;
            }
        }
        Vec::new()
    }
    fn qualified_source(&self, qualifier: &[&str]) -> Option<&RowSource> {
        match self.qualified_sources(qualifier).as_slice() {
            [row] => Some(*row),
            _ => None,
        }
    }
    fn source_ids(&self, parts: &[&str]) -> Option<Vec<String>> {
        Some(match self.column(parts)? {
            ColumnMatch::Known(column) => column.source_ids.clone(),
            ColumnMatch::Unknown => Vec::new(),
        })
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Mode {
    Routine,
    Standard,
    View,
}

pub(super) type InsertColumns<'a> = HashMap<(&'a str, &'a str, &'a str), &'a str>;

pub(super) struct Catalog<'c> {
    pub(super) capture: &'c Capture,
    calls: OnceLock<calls::Catalog<'c>>,
    relationships: OnceLock<Relationships<'c>>,
    columns_by_id: OnceLock<HashMap<&'c str, &'c Value>>,
    insert_columns: OnceLock<Option<InsertColumns<'c>>>,
    relations: OnceLock<references::Relations<'c>>,
    relation_columns: OnceLock<HashMap<&'c str, RelationColumns<'c>>>,
    triggers: OnceLock<HashMap<&'c str, Vec<&'c Value>>>,
}

#[derive(Default)]
struct RelationColumns<'c> {
    rows: Vec<&'c Value>,
    resolved: OnceLock<Arc<Vec<ResolvedColumn>>>,
}

struct Relationships<'c> {
    ids: HashSet<&'c str>,
    dependencies: HashMap<(&'c str, &'c str), Vec<&'c Value>>,
}

impl<'c> Catalog<'c> {
    pub(super) fn new(capture: &'c Capture) -> Self {
        Self {
            capture,
            calls: OnceLock::new(),
            relationships: OnceLock::new(),
            columns_by_id: OnceLock::new(),
            insert_columns: OnceLock::new(),
            relations: OnceLock::new(),
            relation_columns: OnceLock::new(),
            triggers: OnceLock::new(),
        }
    }

    pub(super) fn calls(&self) -> &calls::Catalog<'c> {
        self.calls.get_or_init(|| calls::Catalog::new(self.capture))
    }

    pub(super) fn relations(&self) -> &references::Relations<'c> {
        self.relations
            .get_or_init(|| references::Relations::new(self.capture))
    }

    fn includes_schema(&self, schema: &str) -> bool {
        let filters = &self.capture.snapshot["schemas"];
        if let Some(include) = filters["include"].as_array() {
            return include.iter().any(|s| s == schema);
        }
        !schema.starts_with("pg_")
            && schema != "information_schema"
            && !list(&filters["exclude"]).iter().any(|s| s == schema)
    }

    // An uncaptured schema can hide a match later in the search path.
    pub(super) fn can_search_relation(&self, schema: &str, name: &str) -> bool {
        match schema {
            "$user" | "pg_temp" => false,
            "pg_catalog" => !self.relations().catalog.contains(name),
            _ => self.includes_schema(schema),
        }
    }

    pub(super) fn can_search_routines(&self, schema: &str) -> bool {
        schema != "$user"
            && (schema == "pg_catalog"
                || self.calls().has_overloads
                || self.includes_schema(schema))
    }

    fn columns(&self, relation: &str) -> Option<&RelationColumns<'c>> {
        self.relation_columns
            .get_or_init(|| {
                let mut columns = HashMap::<_, RelationColumns>::new();
                for column in list(&self.capture.snapshot["columns"]) {
                    columns
                        .entry(field(column, "objectId"))
                        .or_default()
                        .rows
                        .push(column);
                }
                columns
            })
            .get(relation)
    }

    pub(super) fn relation_columns(&self, relation: &str) -> Option<&[&'c Value]> {
        Some(&self.columns(relation)?.rows)
    }

    fn resolved_columns(&self, relation: &str) -> Option<&Arc<Vec<ResolvedColumn>>> {
        let columns = self.columns(relation)?;
        Some(columns.resolved.get_or_init(|| {
            let resolved = columns.rows.iter().map(|col| ResolvedColumn {
                name: field(col, "name").into(),
                source_ids: vec![field(col, "id").into()],
                shape: composite::Shape {
                    oid: field(col, "typeOID").into(),
                    fields: None,
                },
                ..ResolvedColumn::default()
            });
            Arc::new(resolved.collect())
        }))
    }

    pub(super) fn trigger_tables(&self, owner: &Value) -> Option<Vec<String>> {
        let triggers = self.triggers.get_or_init(|| {
            let mut triggers = HashMap::<_, Vec<_>>::new();
            for edge in list(&self.capture.snapshot["relationships"]) {
                if edge["kind"] == "executes"
                    && let Some(target) = edge["target"].as_str()
                {
                    triggers.entry(target).or_default().push(edge);
                }
            }
            triggers
        });
        let mut tables = Vec::new();
        for edge in triggers.get(owner.as_str()?).into_iter().flatten() {
            let parent =
                self.relations().by_id.get(edge["source"].as_str()?)?["parentId"].as_str()?;
            if !tables.iter().any(|table| table == parent) {
                tables.push(parent.to_owned());
            }
        }
        Some(tables)
    }

    pub(super) fn predicate_edges(&self, result: &mut AnalysisResult) {
        let owners: HashSet<_> = self
            .capture
            .metadata
            .iter()
            .filter(|(kind, _)| kind == "whole_predicate")
            .map(|(_, row)| field(row, "id"))
            .collect();
        if owners.is_empty() {
            return;
        }
        for object in list(&self.capture.snapshot["objects"]) {
            let source = field(object, "id");
            if !owners.contains(source) {
                continue;
            }
            if let Some(columns) = self.relation_columns(field(object, "parentId")) {
                for column in columns {
                    let target = field(column, "id");
                    result.edge(self, source, "reads", target, "parsed");
                }
            }
        }
    }

    fn column(&self, id: &str) -> Option<&'c Value> {
        self.columns_by_id
            .get_or_init(|| {
                list(&self.capture.snapshot["columns"])
                    .iter()
                    .map(|column| (field(column, "id"), column))
                    .collect()
            })
            .get(id)
            .copied()
    }

    pub(super) fn column_parent(&self, id: &str) -> Option<&'c str> {
        self.column(id).map(|col| field(col, "objectId"))
    }

    pub(super) fn insert_columns(&self) -> Option<&InsertColumns<'c>> {
        self.insert_columns
            .get_or_init(|| self.build_insert_columns())
            .as_ref()
    }

    fn build_insert_columns(&self) -> Option<InsertColumns<'c>> {
        let objects = &self.relations().by_id;
        let columns = self.capture.snapshot["columns"].as_array()?;
        let mut index = InsertColumns::with_capacity(columns.len());
        for column in columns {
            let owner = objects.get(column["objectId"].as_str()?)?;
            if !matches!(
                owner["kind"].as_str(),
                Some("table" | "foreign" | "view" | "matview")
            ) {
                return None;
            }
            let key = (
                owner["schema"].as_str()?,
                owner["name"].as_str()?,
                column["name"].as_str()?,
            );
            index.insert(key, column["id"].as_str()?);
        }
        Some(index)
    }

    pub(super) fn has_edge(&self, id: &str) -> bool {
        self.relationships().ids.contains(id)
    }

    pub(super) fn has_standard_dependencies(&self, owner: &str) -> bool {
        let deps = &self.relationships().dependencies;
        deps.contains_key(&(owner, "depends-on")) || deps.contains_key(&(owner, "calls"))
    }

    fn relationships(&self) -> &Relationships<'c> {
        self.relationships.get_or_init(|| {
            let relationships = list(&self.capture.snapshot["relationships"]);
            let mut ids = HashSet::with_capacity(relationships.len());
            let mut dependencies: HashMap<_, Vec<_>> = HashMap::new();
            for e in relationships {
                ids.insert(field(e, "id"));
                let kind = field(e, "kind");
                if matches!(kind, "selects" | "depends-on" | "calls")
                    && e["provenance"] == "catalog"
                {
                    dependencies
                        .entry((field(e, "source"), kind))
                        .or_default()
                        .push(e);
                }
            }
            Relationships { ids, dependencies }
        })
    }
}

pub(super) struct PlScope<'a> {
    pub variables: &'a HashMap<String, Vec<String>>,
    pub conflict: &'a str,
    pub delta: isize,
}

struct Resolver<'a, 'c> {
    pl: Option<PlScope<'a>>,
    whole_events: Vec<String>,
    scalar_shapes: HashMap<i64, composite::Shape>,
    calls: &'a calls::Catalog<'c>,
    catalog: &'a Catalog<'c>,
    owner: &'a Value,
    mode: Mode,
    result: &'a mut AnalysisResult,
    source: EvidenceSource<'a>,
    tokens: Vec<[usize; 2]>,
    catalog_deps: HashMap<&'a str, &'a str>,
    catalog_relations: HashSet<&'a str>,
    tables: BTreeSet<(String, String)>,
    precise: HashSet<(String, String)>,
    uncertain: HashSet<String>,
    whole_rows: HashSet<String>,
}

impl<'a, 'c> Resolver<'a, 'c> {
    fn parse(
        catalog: &'a Catalog<'c>,
        owner: &'a Value,
        mode: Mode,
        src: &'a str,
        parser: &mut Parser,
        result: &'a mut AnalysisResult,
    ) -> Option<(Value, Self)> {
        let (tree, tokens) = parser.sql_scan(src)?;
        let source = EvidenceSource::new(src, field(owner, "definition"));
        let resolver = Self::with_tokens(catalog, owner, mode, source, tokens, result);
        Some((tree, resolver))
    }

    fn with_tokens(
        catalog: &'a Catalog<'c>,
        owner: &'a Value,
        mode: Mode,
        source: EvidenceSource<'a>,
        tokens: Vec<[usize; 2]>,
        result: &'a mut AnalysisResult,
    ) -> Self {
        let mut catalog_deps = HashMap::new();
        let mut catalog_relations = HashSet::new();
        let kind = if mode == Mode::View {
            "selects"
        } else {
            "depends-on"
        };
        for &e in catalog
            .relationships()
            .dependencies
            .get(&(field(owner, "id"), kind))
            .into_iter()
            .flatten()
        {
            if e["source"] != owner["id"] {
                continue;
            }
            let id = field(e, "target");
            catalog_deps.insert(id, field(e, "id"));
            catalog_relations.insert(catalog.column_parent(id).unwrap_or(id));
        }
        Self {
            pl: None,
            whole_events: Vec::new(),
            scalar_shapes: HashMap::new(),
            calls: catalog.calls(),
            catalog,
            owner,
            mode,
            result,
            source,
            tokens,
            catalog_deps,
            catalog_relations,
            tables: BTreeSet::new(),
            precise: HashSet::new(),
            uncertain: HashSet::new(),
            whole_rows: HashSet::new(),
        }
    }
    fn id(&self) -> &'a str {
        field(self.owner, "id")
    }
    fn edge(&mut self, kind: &str, target: &str, origin: &str) -> String {
        self.edge_from(self.id(), kind, target, origin)
    }

    fn edge_from(&mut self, source: &str, kind: &str, target: &str, origin: &str) -> String {
        self.result.edge(self.catalog, source, kind, target, origin)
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
        if self.mode == Mode::View && whole {
            self.whole_events.extend(ids.iter().cloned());
        }
        for target in ids {
            let parent = self.catalog.column_parent(target)?;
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
        let cols = self.catalog.resolved_columns(rel)?;
        if let Some(col) = field_name {
            return cols
                .iter()
                .find(|c| c.name == col)
                .map(|c| c.source_ids.clone());
        }
        Some(cols.iter().flat_map(|c| c.source_ids.clone()).collect())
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
                    .flat_map(|column| column.source_ids)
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
    fn row_source(&mut self, item: &Value, s: &mut Scope) -> Option<()> {
        let (tag, n) = item.as_object()?.iter().next()?;
        let mut binding = match tag.as_str() {
            "RangeVar" => {
                let name = field(n, "relname");
                let schema = field(n, "schemaname");
                if schema.is_empty()
                    && let Some(cte) = s.ctes.get(name)
                {
                    let (columns, cardinality) = self.resolve_cte(cte, s)?;
                    RowSource {
                        name: name.into(),
                        columns,
                        cardinality,
                        row_type: oid::RECORD.into(),
                        ..RowSource::default()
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
                    RowSource {
                        schema: obj.map_or("", |o| field(o, "schema")).into(),
                        name: name.into(),
                        columns: self
                            .catalog
                            .resolved_columns(id)
                            .cloned()
                            .unwrap_or_default(),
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
                        ..RowSource::default()
                    }
                }
            }
            "RangeSubselect" => {
                let mut visible = s.clone();
                if n["lateral"] != true {
                    visible.levels.last_mut()?.clear();
                }
                let (columns, cardinality) =
                    self.select_with_rows(&n["subquery"]["SelectStmt"], &visible)?;
                RowSource {
                    columns: Arc::new(columns),
                    cardinality,
                    ..RowSource::default()
                }
            }
            "RangeFunction" => cardinality::range_function(self, n, s)?,
            "JsonTable" => cardinality::json_table(self, n, s)?,
            "RangeTableFunc" => cardinality::xml_table(self, n, s)?,
            "RangeTableSample" => {
                let mut ids = self.expr(&n["args"], s)?;
                merge(&mut ids, self.expr(&n["repeatable"], s)?);
                self.row_source(&n["relation"], s)?;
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
            let aliases = names(&alias["colnames"]);
            if aliases.len() > binding.columns.len() {
                return None;
            }
            if !aliases.is_empty() {
                apply_aliases(Arc::make_mut(&mut binding.columns).as_mut_slice(), aliases);
            }
        }
        s.levels.last_mut()?.push(binding);
        Some(())
    }
    fn select(&mut self, n: &Value, parent: &Scope) -> Option<Vec<ResolvedColumn>> {
        self.select_with_rows(n, parent).map(|(columns, _)| columns)
    }
    fn select_with_rows(
        &mut self,
        n: &Value,
        parent: &Scope,
    ) -> Option<(Vec<ResolvedColumn>, Rows)> {
        if !n.is_object() {
            return None;
        }
        let mut s = parent.child();
        self.with(n, &mut s)?;
        if !matches!(field(n, "op"), "" | "SETOP_NONE") {
            return self.set_operation(n, &s);
        }
        if let Some(values) = n.get("valuesLists") {
            let mut out: Vec<ResolvedColumn> = Vec::new();
            for (i, row) in list(values).iter().enumerate() {
                for (j, v) in list(&row["List"]["items"]).iter().enumerate() {
                    let mut value = self.expression_column(v, &s)?;
                    if i == 0 {
                        value.name = format!("column{}", j + 1);
                        out.push(value);
                    } else {
                        let column = out.get_mut(j)?;
                        merge(&mut column.source_ids, value.source_ids);
                        merge(&mut column.whole, value.whole);
                        column.shape.merge_type(&value.shape);
                    }
                }
            }
            return Some((out, Rows::default()));
        }
        for item in list(&n["fromClause"]) {
            self.row_source(item, &mut s)?;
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
        let columns = self.outputs(&n["targetList"], &s)?;
        self.expr(&n["whereClause"], &s)?;
        let having = self.expr(&n["havingClause"], &s)?;
        let mut group_ids = Vec::new();
        for item in list(&n["groupClause"]) {
            merge(&mut group_ids, self.clause(item, &s, &columns, true)?);
        }
        let (limit, sort_ids) = self.tail(n, &s, &columns)?;
        let mut distinct = Vec::new();
        for item in list(&n["distinctClause"]) {
            merge(&mut distinct, self.clause(item, &s, &columns, false)?);
        }
        let clauses = cardinality::Clauses {
            having,
            group: group_ids,
            limit,
            sort: sort_ids,
            distinct,
        };
        let rows = cardinality::finalize(self, n, &s, &columns, clauses)?;
        Some((columns, rows))
    }
    fn expression_column(&mut self, v: &Value, s: &Scope) -> Option<ResolvedColumn> {
        let before = self.whole_events.len();
        let source_ids = self.expr(v, s)?;
        let whole = source_ids
            .iter()
            .filter(|id| self.whole_events[before..].contains(id))
            .cloned()
            .collect();
        Some(ResolvedColumn {
            source_ids,
            whole,
            shape: composite::shape(self, v, s),
            ..ResolvedColumn::default()
        })
    }
    fn outputs(&mut self, v: &Value, s: &Scope) -> Option<Vec<ResolvedColumn>> {
        let mut columns = Vec::new();
        for t in list(v) {
            let r = &t["ResTarget"];
            let v = &r["val"];
            let parts = names(&v["ColumnRef"]["fields"]);
            if parts.last() == Some(&"*") {
                let (expanded, _) = self.expand_star(&v["ColumnRef"], &parts, s)?;
                columns.extend(expanded);
                continue;
            }
            let mut operand = v;
            while let Some(col) = operand.get("CollateClause") {
                operand = &col["arg"];
            }
            if operand["SubLink"]["subLinkType"] == "EXPR_SUBLINK" {
                let projected = self.select(&operand["SubLink"]["subselect"]["SelectStmt"], s)?;
                let [column] = projected.as_slice() else {
                    return None;
                };
                columns.push(ResolvedColumn {
                    name: r["name"].as_str().unwrap_or(&column.name).into(),
                    ..column.clone()
                });
                continue;
            }
            let mut column = self.expression_column(v, s)?;
            column.name = r["name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| select_expr::label(v));
            columns.push(column);
        }
        Some(columns)
    }
    fn finish(&mut self) {
        for (kind, table) in std::mem::take(&mut self.tables) {
            if kind == "reads" && self.uncertain.contains(&table) {
                self.edge(&kind, &table, "fallback");
                continue;
            }
            if !standard::keep_table(self, &kind, &table) {
                continue;
            }
            if let Some(origin) = standard::origin(self, &table) {
                self.edge(&kind, &table, origin);
            }
        }
    }
}
fn rename(columns: &mut [ResolvedColumn], v: &Value) -> Option<()> {
    let aliases = names(v);
    if aliases.len() > columns.len() {
        return None;
    }
    apply_aliases(columns, aliases);
    Some(())
}
fn apply_aliases(columns: &mut [ResolvedColumn], aliases: Vec<&str>) {
    for (column, name) in columns.iter_mut().zip(aliases) {
        column.name = name.into();
    }
}
pub(super) fn standard(
    catalog: &Catalog,
    p: &mut Parser,
    r: &Value,
    result: &mut AnalysisResult,
) -> Option<()> {
    let src = field(r, "definition");
    let (tree, mut a) = Resolver::parse(catalog, r, Mode::Standard, src, p, result)?;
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
pub(super) fn routine(
    catalog: &Catalog,
    p: &mut Parser,
    r: &Value,
    result: &mut AnalysisResult,
) -> Option<()> {
    let src = field(r, "body");
    let (tree, mut a) = Resolver::parse(catalog, r, Mode::Routine, src, p, result)?;
    for stmt in list(&tree["stmts"]) {
        a.statement(&stmt["stmt"])?;
    }
    a.finish();
    Some(())
}
pub(super) fn pl_fragment(
    catalog: &Catalog,
    owner: &Value,
    tree: &Value,
    tokens: Vec<[usize; 2]>,
    scope: PlScope,
    source: EvidenceSource<'_>,
) -> Option<AnalysisResult> {
    let mut result = AnalysisResult::default();
    let mut a = Resolver::with_tokens(catalog, owner, Mode::Routine, source, tokens, &mut result);
    a.pl = Some(scope);
    if tree.is_array() {
        a.expr(tree, &Scope::default())?;
    } else {
        for stmt in list(&tree["stmts"]) {
            a.statement(&stmt["stmt"])?;
        }
    }
    a.finish();
    Some(result)
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod view_tests;

pub(super) fn views(catalog: &Catalog, p: &mut Parser, result: &mut AnalysisResult) -> Option<()> {
    let mut views = Vec::new();
    for def in list(&catalog.capture.snapshot["definitions"]) {
        let object = catalog.relations().by_id.get(field(def, "ownerId"))?;
        if matches!(field(object, "kind"), "view" | "matview") {
            views.push(def);
        }
    }
    super::batch(&views, p, result, |defs, p, out| {
        for def in defs {
            analyze_view(catalog, p, out, def)?;
        }
        Some(())
    })
}
fn analyze_view(
    catalog: &Catalog,
    p: &mut Parser,
    result: &mut AnalysisResult,
    def: &Value,
) -> Option<()> {
    let owner = field(def, "ownerId");
    let sql = field(def, "sql");
    let object = catalog.relations().by_id.get(owner)?;
    let r = json!({"id":owner,"schema":object["schema"],"name":object["name"],"language":"sql","definition":sql});
    let (tree, mut resolver) = Resolver::parse(catalog, &r, Mode::View, sql, p, result)?;
    let [stmt] = list(&tree["stmts"]) else {
        return None;
    };
    let columns = resolver.select(&stmt["stmt"]["SelectStmt"], &Scope::default())?;
    resolver.record_view_lineage(columns);
    Some(())
}

impl Resolver<'_, '_> {
    fn record_view_lineage(&mut self, columns: Vec<ResolvedColumn>) {
        // select() already recorded view dependencies. Only pair columns with reliable positions.
        let Some(outputs) = self.catalog.relation_columns(self.id()) else {
            return;
        };
        if columns.len() != outputs.len()
            || outputs
                .iter()
                .enumerate()
                .any(|(i, col)| col["position"].as_u64() != Some(i as u64 + 1))
        {
            return;
        }
        for (output, column) in outputs.iter().zip(columns) {
            let source = field(output, "id");
            for target in column.source_ids {
                let corroborated = self.catalog_deps.contains_key(target.as_str())
                    || column.whole.contains(&target)
                        && self
                            .catalog
                            .column_parent(&target)
                            .is_some_and(|parent| self.catalog_relations.contains(parent));
                if source != &target && corroborated {
                    self.edge_from(source, "selects", &target, "parsed");
                }
            }
        }
    }
}

#[test]
fn views_retain_existing_edges_when_a_view_has_unordered_outputs() {
    let mut capture = Capture {
        version: 160000,
        metadata: Vec::new(),
        snapshot: json!({
            "objects": [
                {"id":"t","schema":"s","name":"t","kind":"table"},
                {"id":"v","schema":"s","name":"v","kind":"view"},
                {"id":"w","schema":"s","name":"w","kind":"view"},
            ],
            "columns": [
                {"id":"c","objectId":"t","name":"n","position":1},
                {"id":"v1","objectId":"v","name":"n","position":2},
                {"id":"w1","objectId":"w","name":"n","position":1},
            ],
            "relationships": [
                {"id":"selects|w|c","kind":"selects","source":"w","target":"c","provenance":"catalog"},
            ],
            "definitions": [
                {"ownerId":"v","sql":"SELECT n FROM s.t"},
                {"ownerId":"v","sql":"SELECT n FROM s.t"},
                {"ownerId":"w","sql":"SELECT n FROM s.t"},
            ],
        }),
    };
    // Repeat the same owners across the split, including an odd last item.
    let defs = capture.snapshot["definitions"].as_array_mut().unwrap();
    *defs = defs.iter().cycle().take(65).cloned().collect();
    let catalog = Catalog::new(&capture);
    let mut result = AnalysisResult::default();
    result.edge(&catalog, "w1", "selects", "c", "parsed");
    views(&catalog, &mut Parser::for_test(), &mut result).unwrap();
    assert_eq!(
        result
            .edges
            .iter()
            .map(|edge| field(edge, "id"))
            .collect::<Vec<_>>(),
        ["selects|w1|c", "selects|v|c"]
    );
    assert_eq!(result.proofs.len(), 65);
    assert_eq!(result.proofs[64]["id"], "e64");
}

#[cfg(test)]
fn three_column_table() -> Capture {
    Capture {
        version: 160000,
        metadata: Vec::new(),
        snapshot: json!({
            "objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
            "columns":[{"id":"a","objectId":"t","name":"a","position":1},
                       {"id":"b","objectId":"t","name":"b","position":2},
                       {"id":"c","objectId":"t","name":"c","position":3}],
        }),
    }
}

#[cfg(test)]
fn select_for_test(capture: &Capture, sql: &str) -> (Vec<ResolvedColumn>, Rows) {
    let owner = json!({"id":"f","definition":sql});
    let catalog = Catalog::new(capture);
    let mut result = AnalysisResult::default();
    let (tree, mut resolver) = Resolver::parse(
        &catalog,
        &owner,
        Mode::Routine,
        sql,
        &mut Parser::for_test(),
        &mut result,
    )
    .unwrap();
    resolver
        .select_with_rows(&tree["stmts"][0]["stmt"]["SelectStmt"], &Scope::default())
        .unwrap()
}

#[test]
fn values_merge_sources_by_column_in_row_order() {
    let sql = "SELECT v.* FROM s.t,
        LATERAL (VALUES (t.b, t.a), (t.c, t.a), (t.b, t.c)) AS v";
    let (columns, _) = select_for_test(&three_column_table(), sql);
    assert_eq!(columns[0].name, "column1");
    assert_eq!(columns[0].source_ids, ["b", "c"]);
    assert_eq!(columns[1].name, "column2");
    assert_eq!(columns[1].source_ids, ["a", "c"]);
}

#[test]
fn using_keeps_key_alias_and_first_seen_row_dependencies() {
    let sql = "SELECT keys.k FROM
        (SELECT DISTINCT b AS k, a FROM s.t OFFSET 1) l
        JOIN (SELECT DISTINCT c AS k, b FROM s.t OFFSET 1) r USING (k) AS keys";
    let (columns, rows) = select_for_test(&three_column_table(), sql);
    assert_eq!(columns[0].source_ids, ["b", "c"]);
    assert_eq!(rows.existence, ["b", "a", "c"]);
    assert_eq!(rows.count, ["b", "a", "c"]);
}

#[test]
fn set_operations_distinguish_column_lineage_from_row_dependencies() {
    let capture = three_column_table();
    let distinct = &["c"][..];
    let all = &["c", "a", "b"][..];
    for (op, existence, count) in [
        ("UNION ALL", &[][..], distinct),
        ("UNION", &[][..], all),
        ("INTERSECT", &["a", "b"][..], all),
        ("EXCEPT ALL", &["a", "b", "c"][..], all),
    ] {
        let sql = format!("SELECT a, b FROM s.t {op} SELECT DISTINCT ON (c) b, a FROM s.t");
        let (columns, rows) = select_for_test(&capture, &sql);
        if op == "EXCEPT ALL" {
            assert_eq!(columns[0].source_ids, ["a"]);
            assert_eq!(columns[1].source_ids, ["b"]);
        } else {
            assert_eq!(columns[0].source_ids, ["a", "b"], "{op}");
            assert_eq!(columns[1].source_ids, ["b", "a"], "{op}");
        }
        assert_eq!(rows.existence, existence, "{op}");
        assert_eq!(rows.count, count, "{op}");
    }
}

#[test]
fn nested_distinct_keeps_inherited_dependencies_before_new_columns() {
    let columns: Vec<_> = (1..=48)
        .map(|i| {
            let name = format!("c{i}");
            json!({"id":name,"objectId":"t","name":name,"position":i})
        })
        .collect();
    let capture = Capture {
        version: 160000,
        metadata: vec![(
            "catalog_overload".into(),
            json!({"schema":"pg_catalog","name":"count","inputCount":0,"aggregate":true}),
        )],
        snapshot: json!({
            "objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
            "columns":columns,
        }),
    };
    let sql = "SELECT 1 FROM (
        SELECT DISTINCT c42, src.*, c2 FROM (SELECT DISTINCT ON (c7) * FROM s.t) src
    ) deduplicated HAVING count(*) > 0";
    let (columns, rows) = select_for_test(&capture, sql);
    let expected: Vec<_> = [7, 42]
        .into_iter()
        .chain((1..=48).filter(|i| ![7, 42].contains(i)))
        .map(|i| format!("c{i}"))
        .collect();
    assert_eq!(columns.len(), 1);
    assert_eq!(rows.count, expected);
    assert_eq!(rows.existence, expected);
}

#[test]
fn quantified_subquery_reads_inner_then_outer_columns() {
    let sql = "SELECT outer_row.n = ANY (SELECT inner_row.n FROM s.t inner_row) FROM s.t outer_row";
    let owner = json!({"id":"f","name":"f","language":"sql","definition":sql,"body":sql});
    let capture = Capture {
        version: 160000,
        metadata: Vec::new(),
        snapshot: json!({"objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
        "columns":[{"id":"col","objectId":"t","name":"n","position":1}],"relationships":[]}),
    };
    let mut result = AnalysisResult::default();
    routine(
        &Catalog::new(&capture),
        &mut Parser::for_test(),
        &owner,
        &mut result,
    )
    .unwrap();
    let spans: Vec<_> = result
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
        version: 160000,
        metadata: vec![("routine".into(), r.clone()), ("routine".into(), g)],
        snapshot: json!({"objects":[{"id":"t","schema":"s","name":"t","kind":"table"}],
    "columns":[{"id":"cn","name":"n","objectId":"t","position":1},{"id":"ci","name":"id","objectId":"t","position":2}],
    "relationships":[{"id":"calls|f|g","kind":"calls","source":"f","target":"g","provenance":"catalog"},
    {"id":"dep_cn","kind":"depends-on","source":"f","target":"cn","provenance":"catalog"},{"id":"dep_ci","kind":"depends-on","source":"f","target":"ci","provenance":"catalog"}]}),
    };
    let mut result = AnalysisResult::default();
    standard(
        &Catalog::new(&capture),
        &mut Parser::for_test(),
        &r,
        &mut result,
    )
    .unwrap();
    assert_eq!(result.proofs.len(), 1);
    assert_eq!(result.proofs[0]["relationshipId"], "calls|f|g");
    assert_eq!(result.removed.len(), 2);
    assert_eq!(
        result
            .edges
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["reads|f|cn", "reads|f|ci"]
    );
}
