use super::{Catalog, Changes, Mode, Parser, Range, Resolver, Scope, field, list};
use serde_json::Value;

pub(super) struct Rows {
    parent: String,
    index: bool,
    ids: Vec<String>,
}

impl Resolver<'_, '_> {
    pub(super) fn record_star(&mut self, s: &Scope, parts: &[&str], ids: &[String]) {
        let Some(rows) = self.predicate_rows.as_mut() else {
            return;
        };
        if parts.len() < 2 || (rows.index && s.levels.len() != 1) {
            return;
        }
        for id in ids {
            if self.indexes.parents.get(id.as_str()) == Some(&rows.parent.as_str())
                && !rows.ids.contains(id)
            {
                rows.ids.push(id.clone());
            }
        }
    }
}

pub(in crate::analysis) fn whole_predicate(
    catalog: &Catalog,
    parser: &mut Parser,
    owner: &Value,
    expr: &Value,
    sql: &str,
    index: bool,
) -> Option<Vec<String>> {
    let parent_id = field(owner, "parentId");
    let parent = list(&catalog.capture.snapshot["objects"])
        .iter()
        .find(|r| r["id"] == parent_id)?;
    let mut scratch = Changes::default();
    let mut existing = super::AddedEdges::default();
    let mut resolver = Resolver::new(
        catalog,
        owner,
        Mode::Routine,
        sql,
        parser,
        &mut scratch,
        &mut existing,
    )?;
    let range = Range {
        schema: field(parent, "schema").into(),
        name: field(parent, "name").into(),
        slots: resolver
            .indexes
            .base
            .get(parent_id)
            .cloned()
            .unwrap_or_default(),
        ..Range::default()
    };
    let scope = Scope {
        levels: vec![vec![range]],
        ..Scope::default()
    };
    resolver.predicate_rows = Some(Rows {
        parent: parent_id.into(),
        index,
        ids: Vec::new(),
    });
    resolver.expr(expr, &scope)?;
    Some(resolver.predicate_rows?.ids)
}

#[test]
fn derived_policy_stars_report_only_owner_origins_in_projection_order() {
    use crate::catalog::Capture;
    use serde_json::json;
    let owner = json!({"id":"p","parentId":"t","kind":"policy","name":"read_subset"});
    let cap = Capture {
        snapshot: json!({"objects":[{"id":"t","kind":"table","name":"items","schema":"s"},owner],
    "columns":[{"id":"a","objectId":"t","name":"a"},{"id":"b","objectId":"t","name":"b"},{"id":"c","objectId":"t","name":"c"}]}),
        metadata: vec![],
        version: 160000,
    };
    let sql = "SELECT EXISTS(SELECT 1 FROM (SELECT items.c AS x, items.a AS y) d WHERE row_to_json(d.*) IS NOT NULL)";
    let mut parser = Parser::new();
    let tree = parser.sql(sql).unwrap();
    let expr = &tree["stmts"][0]["stmt"]["SelectStmt"]["targetList"][0]["ResTarget"]["val"];
    let catalog = Catalog::new(&cap);
    assert_eq!(
        whole_predicate(&catalog, &mut parser, &owner, expr, sql, false).unwrap(),
        ["c", "a"]
    );
    assert!(
        whole_predicate(&catalog, &mut parser, &owner, expr, sql, true)
            .unwrap()
            .is_empty()
    );
}
