use super::{Mode, Range, Resolver, Scope, calls, field, list, merge, names};
use crate::catalog::Capture;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(in crate::analysis) struct Relations<'c> {
    pub(in crate::analysis) by_id: HashMap<&'c str, &'c Value>,
    pub(in crate::analysis) by_name: HashMap<&'c str, Vec<&'c Value>>,
    pub(in crate::analysis) row_types: HashMap<&'c str, Vec<&'c Value>>,
    visible: HashMap<&'c str, &'c Value>,
    pub(in crate::analysis) hidden: HashSet<&'c str>,
    pub(in crate::analysis) catalog: HashSet<&'c str>,
}

impl<'c> Relations<'c> {
    pub(super) fn new(capture: &'c Capture) -> Self {
        let mut result = Self::default();
        for object in list(&capture.snapshot["objects"]) {
            if let Some(id) = object["id"].as_str() {
                result.by_id.entry(id).or_insert(object);
            }
            if matches!(
                field(object, "kind"),
                "table" | "view" | "matview" | "foreign"
            ) && let Some(name) = object["name"].as_str()
            {
                result.by_name.entry(name).or_default().push(object);
            }
        }
        for (kind, row) in &capture.metadata {
            match kind.as_str() {
                "rowtype_relation" => {
                    if let Some(name) = row["name"].as_str() {
                        result.row_types.entry(name).or_default().push(row);
                    }
                }
                "visible_relation" => {
                    if let Some(name) = row["name"].as_str() {
                        result.visible.entry(name).or_insert(row);
                    }
                }
                "hidden_relation" => result.hidden.extend(row.as_str()),
                "catalog_relation" => result.catalog.extend(row.as_str()),
                _ => {}
            }
        }
        result
    }
}

fn system_column(name: &str) -> bool {
    matches!(
        name,
        "tableoid" | "ctid" | "xmin" | "xmax" | "cmin" | "cmax"
    )
}

#[test]
fn relation_index_preserves_resolution_order_and_visibility() {
    use super::{AddedEdges, Catalog, Changes};

    let capture = Capture {
        snapshot: json!({"objects":[
            {"id":"two","kind":"view","schema":"second","name":"orders"},
            {"id":"key","kind":"index","schema":"first","name":"orders"},
            {"id":"one","kind":"table","schema":"first","name":"orders"},
            {"id":"shadow","kind":"foreign","schema":"first","name":"shadow"},
            {"id":"builtin","kind":"matview","schema":"first","name":"builtin"}
        ]}),
        metadata: vec![
            (
                "visible_relation".into(),
                json!({"name":"orders","id":"one"}),
            ),
            (
                "visible_relation".into(),
                json!({"name":"orders","id":"two"}),
            ),
            ("hidden_relation".into(), json!("shadow")),
            ("catalog_relation".into(), json!("builtin")),
        ],
        version: 160000,
    };
    let catalog = Catalog::new(&capture);
    let owner = json!({"id":"r","transitionRelations":{"old":"one"}});
    let mut changes = Changes::default();
    let mut edges = AddedEdges::default();
    let mut r = Resolver::with_tokens(
        &catalog,
        &owner,
        Mode::Routine,
        "",
        Vec::new(),
        &mut changes,
        &mut edges,
    );
    assert!(r.relation("orders", "").is_none());
    assert_eq!(
        r.changes.diagnostics[0]["candidateIds"],
        json!(["two", "one"])
    );
    assert!(r.relation("shadow", "").is_none());
    assert!(r.relation("builtin", "").is_none());
    assert_eq!(r.relation("old", "").unwrap()["id"], "one");
    assert_eq!(r.relation("orders", "first").unwrap()["id"], "one");
    r.mode = Mode::View;
    assert_eq!(r.relation("orders", "").unwrap()["id"], "one");
    assert_eq!(catalog.relations().by_name["orders"].len(), 2);
}
fn qualifier<'s>(scope: &'s Scope, qual: &[&str]) -> Vec<&'s Range> {
    for level in scope.levels.iter().rev() {
        let matches: Vec<_> = level
            .iter()
            .filter(|r| match qual {
                [name] => r.name == *name,
                [schema, name] => r.name == *name && r.schema == *schema,
                _ => false,
            })
            .collect();
        if !matches.is_empty() {
            return matches;
        }
    }
    Vec::new()
}

impl<'a> Resolver<'a, '_> {
    fn span(&self, pos: usize, parts: &[&str], call: bool) -> Option<(usize, usize)> {
        let mut i = self.tokens.binary_search_by_key(&pos, |r| r[0]).ok()?;
        let mut start = i;
        let token = |i: usize| {
            let &[a, b] = self.tokens.get(i)?;
            self.source.sql.get(a..b)
        };
        for (j, part) in parts.iter().enumerate() {
            if j > 0 {
                while !call && start > 0 && token(i) == Some(")") && token(start - 1) == Some("(") {
                    start -= 1;
                    i += 1;
                }
                if token(i)? != "." {
                    return None;
                }
                i += 1;
            }
            let raw = token(i)?;
            i += 1;
            if raw.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("U&\"")) {
                if token(i).is_some_and(|t| t.eq_ignore_ascii_case("uescape")) {
                    i += 2;
                }
                continue;
            }
            let mut word =
                if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    inner.replace("\"\"", "\"")
                } else {
                    raw.to_ascii_lowercase()
                };
            if word.len() > 63 {
                let mut end = 63;
                while !word.is_char_boundary(end) {
                    end -= 1;
                }
                word.truncate(end);
            }
            if word != *part {
                return None;
            }
        }
        if i <= start || call && token(i) != Some("(") {
            return None;
        }
        Some((self.tokens[start][0], self.tokens.get(i - 1)?[1]))
    }
    pub(super) fn proof(
        &mut self,
        edge: &str,
        node: &Value,
        parts: &[&str],
        call: bool,
    ) -> Option<()> {
        let pos = node["location"].as_i64().unwrap_or(0);
        if pos < 0 {
            return Some(());
        }
        let pos = (pos as usize).checked_add_signed(self.pl.as_ref().map_or(0, |pl| pl.delta))?;
        let snippet = self.source.snippet(pos);
        let snippet = if snippet.is_empty() {
            parts.join(".")
        } else {
            snippet.to_owned()
        };
        let mut e = json!({"id":format!("e{}",self.changes.proofs.len()),"ownerId":self.id(),"relationshipId":edge,"provenance":"parsed","snippet":snippet});
        if self.source.definition_start.is_some()
            && let Some((start, end)) = self.span(pos, parts, call)
        {
            let left = self.source.position(start)?;
            e["start"] = left.into();
            e["end"] = (left + self.source.sql.get(start..end)?.encode_utf16().count()).into();
        }
        self.changes.proofs.push(e);
        Some(())
    }
    fn diagnostic(&mut self, kind: &str, label: &str, snippet: &str, ids: Vec<String>) {
        if self.mode == Mode::Standard {
            return;
        }
        let mut d = json!({"ownerId":self.id(),"identifier":label,"reason":kind,"snippet":if snippet.is_empty(){label}else{snippet}});
        if !ids.is_empty() {
            d["candidateIds"] = ids.into();
        }
        self.changes.diagnostics.push(d);
    }
    pub(super) fn relation(&mut self, name: &str, schema: &str) -> Option<&'a Value> {
        let relations = self.catalog.relations();
        if schema.is_empty()
            && let Some(id) = self.owner["transitionRelations"].get(name)
        {
            return relations.by_id.get(id.as_str()?).copied();
        }
        let available = relations
            .by_name
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if !schema.is_empty() {
            let mut matching = available.iter().copied().filter(|o| o["schema"] == schema);
            let first = matching.next()?;
            return matching.next().is_none().then_some(first);
        }
        if self.mode != Mode::Routine {
            let id = relations.visible.get(name)?["id"].as_str()?;
            return available.iter().copied().find(|o| o["id"] == id);
        }
        let catalog = relations.catalog.contains(name);
        if let Some(path) = super::search_path(self.owner) {
            let filters = &self.catalog.capture.snapshot["schemas"];
            for schema in path {
                if schema == "$user" || schema == "pg_catalog" && catalog {
                    break;
                }
                if schema != "pg_catalog"
                    && (schema == "pg_temp"
                        || filters["include"]
                            .as_array()
                            .is_some_and(|v| !v.iter().any(|s| s == schema))
                        || filters["include"].is_null()
                            && (schema.starts_with("pg_")
                                || schema == "information_schema"
                                || list(&filters["exclude"]).iter().any(|s| s == schema)))
                {
                    break;
                }
                if let Some(o) = available.iter().find(|o| o["schema"] == schema) {
                    return Some(o);
                }
            }
            self.diagnostic("missing", name, name, Vec::new());
            return None;
        }
        if catalog {
            return None;
        }
        match available {
            [obj] if !relations.hidden.contains(name) => Some(*obj),
            [_, _, ..] => {
                self.diagnostic(
                    "ambiguous",
                    name,
                    name,
                    available
                        .iter()
                        .map(|o| field(o, "id").to_owned())
                        .collect(),
                );
                None
            }
            _ => None,
        }
    }
    pub(super) fn column(&mut self, n: &Value, s: &Scope) -> Option<Vec<String>> {
        let parts = names(&n["fields"]);
        let (&name, qual) = parts.split_last()?;
        if name == "*" {
            let slots = self.expand_star(n, s)?;
            let ranges = qualifier(s, qual);
            let base_row =
                ranges.len() == 1 && !ranges[0].row_type.is_empty() && ranges[0].row_type != "2249";
            let mut ids = Vec::new();
            for slot in slots {
                if self.mode == Mode::View {
                    self.whole_events.extend(if base_row {
                        slot.ids.clone()
                    } else {
                        slot.whole
                    });
                }
                merge(&mut ids, slot.ids);
            }
            return Some(ids);
        }
        let mut ids = Vec::new();
        let mut candidates = Vec::new();
        let mut hits = 0;
        let mut whole = false;
        let mut parameter = false;
        let mut sys_owner = None;
        let mut whole_ids = Vec::new();
        let mut inspect = |r: &Range, ids: &mut Vec<String>| {
            let mut hits = 0;
            for slot in r.slots.iter().filter(|s| s.name == name) {
                merge(ids, slot.ids.clone());
                merge(&mut whole_ids, slot.whole.clone());
                hits += 1;
            }
            if hits == 0 && r.system && system_column(name) {
                1
            } else {
                hits
            }
        };
        if qual.is_empty() {
            for level in s.levels.iter().rev() {
                for r in level.iter().filter(|r| !r.qualified_only) {
                    hits += inspect(r, &mut ids);
                    if system_column(name) && !r.system_owner.is_empty() {
                        sys_owner = Some(r.system_owner.as_str());
                    }
                }
                if hits > 0 {
                    break;
                }
                if level.iter().any(|r| r.unknown) {
                    hits = 1;
                    break;
                }
            }
            if hits == 0 {
                let ranges = qualifier(s, &[name]);
                hits = ranges.len();
                for r in ranges {
                    whole = !r.row_type.is_empty() && r.row_type != "2249";
                    for c in r.slots.iter() {
                        merge(&mut ids, c.ids.clone());
                        merge(&mut whole_ids, c.whole.clone());
                    }
                }
            }
        } else {
            let ranges = qualifier(s, qual);
            for r in &ranges {
                hits += inspect(r, &mut ids);
                if system_column(name) && !r.system_owner.is_empty() {
                    sys_owner = Some(r.system_owner.as_str());
                }
                if hits == 0 {
                    for id in r.slots.iter().flat_map(|c| &c.ids) {
                        if let Some(p) = self.indexes.parents.get(id.as_str()) {
                            merge(&mut candidates, vec![(*p).into()]);
                        }
                    }
                }
            }
            if let [r] = ranges.as_slice()
                && hits == 0
                && !r.unknown
                && calls::method(self, &parts, &r.row_type, n)?
            {
                let ids: Vec<_> = r.slots.iter().flat_map(|c| c.ids.iter().cloned()).collect();
                self.read_fields(&ids, n, qual, true, false)?;
                return Some(ids);
            }
            if ranges.len() > 1 {
                hits = ranges.len();
            }
        }
        if self.pl.is_some()
            && let Some(choice) =
                super::pl_conflict::choose(self, &parts, &qualifier(s, qual), hits, &ids)
        {
            ids = choice.ids;
            candidates = choice.candidates;
            hits = choice.hits;
            whole = choice.whole;
            parameter = true;
            sys_owner = None;
        } else if hits == 0
            && let Some(param) = self.param(&parts)
        {
            ids = param;
            hits = 1;
            parameter = true;
            whole = parts.len() == 1;
        }
        if hits == 1 {
            if self.mode == Mode::View {
                self.whole_events.extend(whole_ids);
            }
            self.read_fields(&ids, n, &parts, whole, parameter)?;
            // Only DML target bindings supply systemOwner, even when the table is also used in FROM.
            if let Some(parent) = sys_owner
                && let Some(origin) = super::standard::origin(self, parent)
            {
                let edge = self.edge("reads", parent, origin);
                if self.mode != Mode::Standard {
                    self.proof(&edge, n, &parts, false)?;
                }
            }
            return Some(ids);
        }
        if hits > 1 {
            candidates = ids;
        }
        let ident = parts.join(".");
        let snip = self
            .source
            .snippet(
                (n["location"].as_u64().unwrap_or(0) as usize)
                    .saturating_add_signed(self.pl.as_ref().map_or(0, |pl| pl.delta)),
            )
            .to_owned();
        self.diagnostic(
            if hits > 1 { "ambiguous" } else { "missing" },
            &ident,
            &snip,
            candidates.clone(),
        );
        if self.mode == Mode::Routine {
            for id in candidates {
                let target = self
                    .indexes
                    .parents
                    .get(id.as_str())
                    .copied()
                    .unwrap_or(&id)
                    .to_owned();
                self.uncertain.insert(target.clone());
                self.tables.insert(("reads".into(), target));
            }
        }
        Some(Vec::new())
    }
}
