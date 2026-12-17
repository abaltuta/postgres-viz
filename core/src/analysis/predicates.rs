use super::{Changes, parser::Parser, query};
use crate::catalog::Capture;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn trigger_ref(v: &Value) -> bool {
    let fields = list(&v["ColumnRef"]["fields"]);
    matches!(fields,[name] | [name,_] if matches!(text(&name["String"],"sval"),"old"|"new"))
        && (fields.len() == 1 || fields[1].get("A_Star").is_some())
}

fn trigger_row(v: &Value) -> bool {
    if trigger_ref(v) {
        return true;
    }
    if let Some(ind) = v.get("A_Indirection")
        && trigger_ref(&ind["arg"])
        && list(&ind["indirection"])
            .first()
            .is_some_and(|x| x.get("String").is_some())
    {
        return trigger_row(&ind["indirection"]);
    }
    match v {
        Value::Array(a) => a.iter().any(trigger_row),
        Value::Object(m) => m.values().any(trigger_row),
        _ => false,
    }
}

fn qualified_star(v: &Value) -> Option<(&str, &str)> {
    let parts = list(&v["ColumnRef"]["fields"]);
    match parts {
        [table, star] if star.get("A_Star").is_some() => {
            Some(("", table["String"]["sval"].as_str()?))
        }
        [schema, table, star] if star.get("A_Star").is_some() => Some((
            schema["String"]["sval"].as_str()?,
            table["String"]["sval"].as_str()?,
        )),
        _ => None,
    }
}

fn any_star(v: &Value) -> bool {
    match v {
        Value::Array(a) => a.iter().any(any_star),
        Value::Object(m) => qualified_star(v).is_some() || m.values().any(any_star),
        _ => false,
    }
}

struct Catalog<'a> {
    capture: &'a Capture,
    columns: Option<HashMap<&'a str, Vec<&'a Value>>>,
    edges: Option<HashSet<Cow<'a, str>>>,
}

impl<'a> Catalog<'a> {
    fn definition(
        &mut self,
        query_catalog: &query::Catalog,
        parser: &mut Parser,
        o: &Value,
        sql: &str,
        kind: &str,
        changes: &mut Changes,
    ) -> Option<()> {
        if kind == "index" && !sql.contains(".*") {
            return Some(());
        }
        let Some(tree) = parser.sql(sql) else {
            return Some(());
        };
        let parent_id = text(o, "parentId");
        let owner = text(o, "id");
        let mut targets = Vec::new();
        let mut predicates = Vec::new();
        for node in list(&tree["stmts"]) {
            let stmt = &node["stmt"];
            match kind {
                "trigger" => {
                    if trigger_row(&stmt["CreateTrigStmt"]["whenClause"]) {
                        let columns = self.columns.get_or_insert_with(|| {
                            let mut columns: HashMap<_, Vec<_>> = HashMap::new();
                            for c in list(&self.capture.snapshot["columns"]) {
                                columns.entry(text(c, "objectId")).or_default().push(c);
                            }
                            columns
                        });
                        targets.extend(
                            columns
                                .get(parent_id)
                                .into_iter()
                                .flatten()
                                .map(|c| text(c, "id").to_owned()),
                        );
                    }
                }
                "policy" => {
                    let policy = &stmt["CreatePolicyStmt"];
                    predicates.extend([&policy["qual"], &policy["with_check"]]);
                }
                "index" => {
                    let index = &stmt["IndexStmt"];
                    for key in list(&index["indexParams"]) {
                        predicates.push(&key["IndexElem"]["expr"]);
                    }
                    predicates.push(&index["whereClause"]);
                }
                _ => unreachable!(),
            }
        }
        for expr in predicates.into_iter().filter(|v| any_star(v)) {
            targets.extend(query::whole_predicate(
                query_catalog,
                parser,
                o,
                expr,
                sql,
                kind == "index",
            )?);
        }
        for target in targets {
            let edges = self.edges.get_or_insert_with(|| {
                list(&self.capture.snapshot["relationships"])
                    .iter()
                    .map(|r| Cow::Borrowed(text(r, "id")))
                    .chain(
                        changes
                            .edges
                            .iter()
                            .map(|r| Cow::Owned(text(r, "id").to_owned())),
                    )
                    .collect()
            });
            let id = format!("reads|{owner}|{target}");
            if !edges.contains(id.as_str()) {
                changes.edges.push(json!({"id":id,"kind":"reads","source":owner,"target":target,"provenance":"parsed"}));
                edges.insert(Cow::Owned(id));
            }
        }
        Some(())
    }
}

pub(super) fn analyze(
    query_catalog: &query::Catalog,
    parser: &mut Parser,
    changes: &mut Changes,
) -> Option<()> {
    let capture = query_catalog.capture;
    let s = &capture.snapshot;
    let definitions = list(&s["definitions"]);
    let objects = list(&s["objects"]);
    let owners: HashMap<_, _> = if definitions.is_empty() {
        HashMap::new()
    } else {
        objects.iter().map(|o| (text(o, "id"), o)).collect()
    };
    let mut catalog = Catalog {
        capture,
        columns: None,
        edges: None,
    };
    for d in definitions {
        let owner = *owners.get(text(d, "ownerId"))?;
        let kind = text(owner, "kind");
        if matches!(kind, "trigger" | "policy" | "index") {
            catalog.definition(query_catalog, parser, owner, text(d, "sql"), kind, changes)?;
        }
    }
    let constraints: HashMap<_, _> = capture
        .metadata
        .iter()
        .filter(|(k, _)| k == "constraint_index")
        .map(|(_, r)| (text(r, "id"), text(r, "sql")))
        .collect();
    if !constraints.is_empty() {
        for o in objects {
            if let Some(sql) = constraints.get(text(o, "id")) {
                catalog.definition(query_catalog, parser, o, sql, "index", changes)?;
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "set PGVIZ_CORPUS to live captures paired with Go snapshots"]
    fn replay_whole_row_definitions() {
        let paths = std::env::var("PGVIZ_CORPUS").unwrap();
        let mut problems = Vec::new();
        let mut checked = 0;
        for dir in std::fs::read_dir(paths).unwrap().filter_map(Result::ok) {
            let path = dir.path();
            if !path.join("input.json").is_file() {
                continue;
            }
            let read = |name: &str| {
                serde_json::from_slice::<Value>(&std::fs::read(path.join(name)).unwrap()).unwrap()
            };
            let input = read("input.json");
            let oracle = read("go.json");
            let c = Capture {
                deferred: Default::default(),
                snapshot: input[0].clone(),
                version: input[1].as_i64().unwrap() as i32,
                metadata: serde_json::from_value(input[2].clone()).unwrap(),
            };
            let old: HashSet<_> = list(&c.snapshot["relationships"])
                .iter()
                .map(|r| text(r, "id"))
                .collect();
            for o in list(&c.snapshot["objects"]).iter().filter(|o| {
                matches!(
                    text(o, "kind"),
                    "trigger" | "policy" | "index" | "constraint"
                )
            }) {
                let id = text(o, "id");
                let mut c = Capture {
                    deferred: Default::default(),
                    snapshot: c.snapshot.clone(),
                    metadata: c.metadata.clone(),
                    version: c.version,
                };
                c.snapshot["definitions"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|d| d["ownerId"] == id);
                c.metadata
                    .retain(|(kind, r)| kind != "constraint_index" || r["id"] == id);
                let mut changes = Changes::default();
                let expected: Vec<_> = list(&oracle["relationships"])
                    .iter()
                    .filter(|r| r["source"] == id && !old.contains(text(r, "id")))
                    .collect();
                let result = analyze(
                    &query::Catalog::new(&c),
                    &mut Parser::for_version(c.version),
                    &mut changes,
                );
                if result.is_none() || expected.into_iter().ne(&changes.edges) {
                    problems.push((
                        path.file_name().unwrap().to_string_lossy().to_string(),
                        o["name"].clone(),
                        result,
                        changes.edges,
                    ));
                }
                checked += 1;
            }
        }
        assert!(checked > 0);
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn whole_trigger_row_excludes_single_fields_and_walks_subscripts() {
        let mut parser = Parser::new();
        for (expr, expected) in [
            ("OLD IS DISTINCT FROM NEW", true),
            ("to_jsonb(NEW.*) IS NOT NULL", true),
            ("(NEW.*).value > 0", false),
            ("NEW.\"*\" > 0", false),
            ("(NEW).values[jsonb_array_length(to_jsonb(OLD))] > 0", true),
        ] {
            let ast = parser.sql(&format!("SELECT {expr}")).unwrap();
            assert_eq!(trigger_row(&ast), expected, "{expr}");
        }
    }

    #[test]
    fn predicate_adds_only_missing_whole_row_edges_in_column_order() {
        let capture = Capture {
            deferred: Default::default(),
            version: 160000,
            metadata: vec![],
            snapshot: json!({"objects":[
        {"id":"r","name":"orders","schema":"s","kind":"table"},
        {"id":"p","name":"visible","schema":"s","kind":"policy","parentId":"r"}
                ],"columns":[{"id":"c1","objectId":"r","name":"first"},{"id":"c2","objectId":"r","name":"last"}],
                "definitions":[{"ownerId":"p","sql":"CREATE POLICY visible ON s.orders USING (row_to_json(orders.*) IS NOT NULL)"}],
                "relationships":[{"id":"reads|p|c1","source":"p","target":"c1","kind":"reads","provenance":"catalog"}]}),
        };
        let mut changes = Changes::default();
        analyze(
            &query::Catalog::new(&capture),
            &mut Parser::new(),
            &mut changes,
        )
        .unwrap();
        assert_eq!(
            changes.edges,
            vec![
                json!({"id":"reads|p|c2","source":"p","target":"c2","kind":"reads","provenance":"parsed"})
            ]
        );
        assert!(changes.proofs.is_empty() && changes.diagnostics.is_empty());
    }
}
