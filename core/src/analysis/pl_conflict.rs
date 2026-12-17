use super::{Range, Resolver, list, merge};
use serde_json::Value;

pub(super) struct Reference {
    pub ids: Vec<String>,
    pub candidates: Vec<String>,
    pub hits: usize,
    pub whole: bool,
}

fn key(parts: &[&str]) -> Option<String> {
    match parts {
        [name] => Some((*name).into()),
        [label, name] => Some(format!("{label}\0{name}")),
        _ => None,
    }
}

pub(super) fn choose(
    a: &Resolver,
    n: &Value,
    parts: &[&str],
    ranges: &[&Range],
    hits: usize,
    sql_ids: &[String],
) -> Option<Reference> {
    let vars = a.owner.get("plVariables")?.as_object()?;
    let policy = a.owner["plConflict"].as_str().unwrap_or("error");
    let (&name, qual) = parts.split_last()?;
    let mut selected = None;
    if let Some(rows) = key(qual).as_deref().and_then(|k| vars.get(k)) {
        let rows = list(rows);
        if rows.is_empty() && (ranges.is_empty() || policy == "use_variable") {
            return Some(Reference {
                ids: vec![],
                candidates: vec![],
                hits: 1,
                whole: false,
            });
        }
        if !rows.is_empty() {
            let mut ids = Vec::new();
            let mut candidates = Vec::new();
            for row in rows {
                let id = row.as_str()?;
                let slots = a.base.get(id)?;
                let mut found = false;
                for slot in slots.iter().filter(|s| s.name == name || name == "*") {
                    merge(&mut ids, slot.ids.clone());
                    found = true;
                }
                if !found && rows.len() == 1 && !slots.is_empty() {
                    candidates.push(id.to_owned());
                }
            }
            let record_hit = !ids.is_empty();
            let sql_hit = ranges
                .iter()
                .any(|r| r.unknown || r.slots.iter().any(|s| s.name == name || name == "*"));
            if policy == "use_variable"
                || n["boundVariable"] == true
                || ranges.is_empty()
                || !sql_hit
                || policy == "error" && !record_hit
            {
                selected = Some(Reference {
                    ids,
                    candidates,
                    hits: usize::from(record_hit),
                    whole: name == "*",
                });
            } else if policy == "error" {
                let mut both = sql_ids.to_vec();
                merge(&mut both, ids);
                selected = Some(Reference {
                    ids: both,
                    candidates: vec![],
                    hits: 2,
                    whole: false,
                });
            }
        }
    }
    if name != "*"
        && let Some(rows) = key(parts).and_then(|k| vars.get(&k))
    {
        let current = selected.as_ref().map_or(hits, |r| r.hits);
        if current == 0 || policy == "use_variable" || n["boundVariable"] == true {
            let mut ids = Vec::new();
            for row in list(rows) {
                for slot in a.base.get(row.as_str()?)?.iter() {
                    merge(&mut ids, slot.ids.clone());
                }
            }
            return Some(Reference {
                ids,
                candidates: vec![],
                hits: 1,
                whole: true,
            });
        }
        if policy == "error" {
            let ids = selected.map_or_else(|| sql_ids.to_vec(), |r| r.ids);
            return Some(Reference {
                ids,
                candidates: vec![],
                hits: current + 1,
                whole: false,
            });
        }
    }
    selected
}

#[cfg(test)]
mod tests {
    use crate::analysis::{Changes, parser::Parser, routines};
    use crate::catalog::Capture;
    use serde_json::json;

    #[test]
    fn returning_fields_respect_pl_record_and_sql_column_precedence() {
        for (version, setting, field, expected, reason) in [
            (17, "error", "id", Some("c_id"), None),
            (18, "use_variable", "id", Some("c_id"), None),
            (18, "use_column", "id", Some("o_id"), None),
            (18, "error", "id", None, Some("ambiguous")),
            (18, "error", "name", Some("c_name"), None),
            (18, "error", "total", None, Some("missing")),
            (18, "use_column", "name", Some("c_name"), None),
        ] {
            let body = format!(
                "#variable_conflict {setting}\nDECLARE v text; BEGIN UPDATE s.orders SET total=0 RETURNING new.{field} INTO v; RETURN NEW; END"
            );
            let def =
                format!("CREATE FUNCTION s.f() RETURNS trigger LANGUAGE plpgsql AS $$ {body} $$");
            let c = Capture {
                deferred: Default::default(),
                version: version * 10000,
                snapshot: json!({"objects":[
            {"id":"C","schema":"s","name":"customers","kind":"table"},{"id":"O","schema":"s","name":"orders","kind":"table"},
            {"id":"T","kind":"trigger","parentId":"C"},{"id":"F","kind":"function","schema":"s","name":"f"}],
            "columns":[{"id":"c_id","objectId":"C","name":"id"},{"id":"c_name","objectId":"C","name":"name"},
            {"id":"o_id","objectId":"O","name":"id"},{"id":"o_total","objectId":"O","name":"total"}],
            "relationships":[{"id":"executes|T|F","source":"T","kind":"executes","target":"F"}]}),
                metadata: vec![(
                    "routine".into(),
                    json!({"id":"F","kind":"f","returns":"trigger","returnType":"2279",
            "language":"plpgsql","schema":"s","name":"f","body":body,"definition":def,"argRelations":[],"argTypes":[],"inputCount":0}),
                )],
            };
            let Changes {
                edges, diagnostics, ..
            } = routines::analyze(
                &crate::analysis::query::Catalog::new(&c),
                &mut Parser::for_version(c.version),
            )
            .unwrap();
            let reads: Vec<_> = edges
                .iter()
                .filter(|e| e["kind"] == "reads" && e["provenance"] == "parsed")
                .map(|e| e["target"].as_str().unwrap())
                .collect();
            assert_eq!(
                reads,
                expected.into_iter().collect::<Vec<_>>(),
                "{version}/{setting}/{field}"
            );
            assert_eq!(
                diagnostics.first().and_then(|d| d["reason"].as_str()),
                reason,
                "{version}/{setting}/{field}"
            );
            if reason.is_some() {
                assert!(
                    edges
                        .iter()
                        .any(|e| e["kind"] == "reads" && e["provenance"] == "fallback")
                );
            }
        }
    }
}
