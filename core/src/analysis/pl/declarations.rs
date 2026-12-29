use super::{Parser, Value, list};
use crate::analysis::evidence::unique_offset;
use crate::analysis::query::{Catalog, search_path};
use std::collections::BTreeMap;
use std::ops::Range;

pub(super) struct Declaration {
    pub line: usize,
    pub block_line: usize,
    pub name: String,
    pub label: Option<String>,
    pub type_schema: Option<String>,
    pub type_name: String,
    has_rowtype_suffix: bool,
    type_range: Range<usize>,
    pub initializer: Option<Range<usize>>,
    pub alias_for: Option<String>,
}

pub(super) fn identifier(raw: &str) -> Option<String> {
    if let Some(quoted) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Some(quoted.replace("\"\"", "\""));
    }
    let mut chars = raw.chars();
    if !chars.next().is_some_and(|c| c == '_' || c.is_alphabetic())
        || !chars.all(|c| c == '_' || c == '$' || c.is_alphanumeric())
    {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

pub(super) fn scan(body: &str, spans: &[[usize; 2]]) -> Option<Vec<Declaration>> {
    let word = |i: usize| {
        spans
            .get(i)
            .and_then(|[a, b]| body.get(*a..*b))
            .unwrap_or("")
    };
    let mut out = Vec::new();
    // Declaration and block tokens are visited in source order.
    let mut previous = 0;
    let mut line_number = 1;
    let mut line_at = |offset: usize| {
        line_number += body.as_bytes()[previous..offset]
            .iter()
            .filter(|&&b| b == b'\n')
            .count();
        previous = offset;
        line_number
    };
    let mut i = 0;
    while i < spans.len() {
        if !word(i).eq_ignore_ascii_case("declare") {
            i += 1;
            continue;
        }
        let label = if i >= 3 && word(i - 3) == "<<" && word(i - 1) == ">>" {
            identifier(word(i - 2))
        } else {
            None
        };
        let group = out.len();
        i += 1;
        while i < spans.len() && !word(i).eq_ignore_ascii_case("begin") {
            if word(i) == ";" {
                i += 1;
                continue;
            }
            let line = line_at(spans[i][0]);
            let name = identifier(word(i))?;
            i += 1;
            if word(i).eq_ignore_ascii_case("constant") {
                i += 1;
            }
            let start = spans.get(i)?[0];
            let first = identifier(word(i))?;
            i += 1;
            let (type_schema, type_name) = if word(i) == "." {
                let name = identifier(word(i + 1))?;
                i += 2;
                (Some(first), name)
            } else {
                (None, first)
            };
            let has_rowtype_suffix = word(i) == "%" && word(i + 1).eq_ignore_ascii_case("rowtype");
            if has_rowtype_suffix {
                i += 2;
            }
            let end = spans.get(i - 1)?[1];
            let alias_for = if type_schema.is_none()
                && type_name == "alias"
                && word(i).eq_ignore_ascii_case("for")
            {
                Some(identifier(word(i + 1)).unwrap_or_else(|| word(i + 1).to_owned()))
            } else {
                None
            };
            if word(i).eq_ignore_ascii_case("not") && word(i + 1).eq_ignore_ascii_case("null") {
                i += 2;
            }
            let init = if matches!(word(i), ":=" | "=") || word(i).eq_ignore_ascii_case("default") {
                Some(spans[i][1])
            } else {
                None
            };
            while i < spans.len() && word(i) != ";" {
                i += 1;
            }
            let semi = spans.get(i)?[0];
            out.push(Declaration {
                name,
                line,
                block_line: 0,
                label: label.clone(),
                type_schema,
                type_name,
                has_rowtype_suffix,
                type_range: start..end,
                initializer: init.map(|s| s..semi),
                alias_for,
            });
            i += 1;
        }
        let line = line_at(spans.get(i)?[0]);
        for decl in &mut out[group..] {
            decl.block_line = line;
        }
    }
    Some(out)
}

impl Declaration {
    fn matches_field(&self, target: &str) -> bool {
        fn unqualify<'a>(target: &'a str, prefix: &str) -> Option<&'a str> {
            target.strip_prefix(prefix)?.strip_prefix('.')
        }
        let target = self
            .label
            .as_deref()
            .and_then(|label| unqualify(target, label))
            .unwrap_or(target);
        unqualify(target, &self.name).is_some()
    }

    pub(super) fn relation_id<'c>(
        &self,
        catalog: &Catalog<'c>,
        routine: &Value,
    ) -> Option<&'c str> {
        let name = self.type_name.as_str();
        let schema = self.type_schema.as_deref();
        let relations = catalog.relations();
        if self.has_rowtype_suffix
            && schema.is_none()
            && (relations.hidden.contains(name) || relations.catalog.contains(name))
        {
            return None;
        }
        let rows = relations.row_types.get(name)?;
        if schema.is_none()
            && let Some(path) = search_path(routine)
        {
            for schema in path {
                if matches!(schema, "$user" | "pg_temp") {
                    return None;
                }
                if let Some(row) = rows.iter().find(|row| row["schema"] == schema) {
                    return row["relation"].as_str().filter(|id| !id.is_empty());
                }
            }
            return None;
        }
        let mut matches = rows
            .iter()
            .filter(|row| schema.is_none_or(|schema| row["schema"] == schema));
        let row = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        row["relation"].as_str().filter(|id| !id.is_empty())
    }
}

#[test]
fn declarations_keep_quoted_type_names_and_alias_targets() {
    let body = r#"DECLARE item "sales.eu"."row.type"%ROWTYPE; arg ALIAS FOR $1; BEGIN NULL; END"#;
    let decls = scan(body, &Parser::for_test().scan(body).unwrap()).unwrap();
    assert_eq!(decls[0].type_schema.as_deref(), Some("sales.eu"));
    assert_eq!(decls[0].type_name, "row.type");
    assert!(decls[0].has_rowtype_suffix);
    assert_eq!(
        &body[decls[0].type_range.clone()],
        r#""sales.eu"."row.type"%ROWTYPE"#
    );
    assert_eq!(decls[1].alias_for.as_deref(), Some("$1"));
}

#[test]
fn row_types_respect_schema_visibility_and_ambiguity() {
    let mut cap = super::super::tests::fixture("plpgsql", "");
    for (schema, id) in [("s", "r1"), ("other", "r2"), ("pg_catalog", "r3")] {
        cap.metadata.push((
            "rowtype_relation".into(),
            serde_json::json!({"schema":schema,"name":"events","relation":id}),
        ));
    }
    let body = "DECLARE a events%ROWTYPE; b s.events%ROWTYPE; c bigint; BEGIN NULL; END";
    let decls = scan(body, &Parser::for_test().scan(body).unwrap()).unwrap();
    let mut routine = cap.metadata[0].1.clone();
    let catalog = Catalog::new(&cap);
    assert_eq!(decls[2].relation_id(&catalog, &routine), None);
    assert_eq!(decls[0].relation_id(&catalog, &routine), None);
    routine["searchPath"] = serde_json::json!([]);
    assert_eq!(decls[0].relation_id(&catalog, &routine), Some("r3"));
    routine["searchPath"] = serde_json::json!(["other", "s"]);
    assert_eq!(decls[0].relation_id(&catalog, &routine), Some("r3"));
    routine["searchPath"] = serde_json::json!(["other", "pg_catalog", "s"]);
    assert_eq!(decls[0].relation_id(&catalog, &routine), Some("r2"));
    routine["searchPath"] = serde_json::json!(["$user", "s", "pg_catalog"]);
    assert_eq!(decls[0].relation_id(&catalog, &routine), None);
    cap.metadata
        .push(("hidden_relation".into(), "events".into()));
    routine["searchPath"] = serde_json::json!(["s"]);
    let catalog = Catalog::new(&cap);
    assert_eq!(decls[0].relation_id(&catalog, &routine), None);
    assert_eq!(decls[1].relation_id(&catalog, &routine), Some("r1"));
}

#[test]
fn repaired_records_check_fields_on_each_declaration() {
    let mut parser = Parser::for_test();
    for (field, valid) in [("actor", true), ("missing", false)] {
        let body = format!(
            "<<log>> DECLARE a s.\r\nevents%ROWTYPE; b s.events%ROWTYPE; BEGIN a.actor := 1; log.b.{field} := 2; END"
        );
        let mut cap = super::super::tests::fixture("plpgsql", &body);
        cap.metadata.push((
            "rowtype_relation".into(),
            serde_json::json!({"schema":"s","name":"events","relation":"r1"}),
        ));
        let routine = &cap.metadata[0].1;
        let decls = scan(&body, &parser.scan(&body).unwrap()).unwrap();
        let parsed = parse(&Catalog::new(&cap), routine, &mut parser, &decls).unwrap();
        assert_eq!(parsed.is_ok(), valid, "{field}");
        if let Ok(tree) = parsed {
            let datums = list(&tree[0]["PLpgSQL_function"]["datums"]);
            let b = datums
                .iter()
                .find(|datum| datum["PLpgSQL_rec"]["refname"] == "b")
                .unwrap();
            assert_eq!(b["PLpgSQL_rec"]["lineno"], 2);
        }
    }
}

#[test]
fn unavailable_pl_parser_does_not_trigger_syntax_fallback() {
    let cap = super::super::tests::fixture("plpgsql", "BEGIN NULL; END\0");
    let mut parser = Parser::for_test();
    assert!(parse(&Catalog::new(&cap), &cap.metadata[0].1, &mut parser, &[]).is_none());
}

pub(super) fn parse(
    catalog: &Catalog,
    routine: &Value,
    parser: &mut Parser,
    declarations: &[Declaration],
) -> Option<Result<Value, ()>> {
    let definition = routine["definition"].as_str()?;
    let body = routine["body"].as_str()?;
    let mut parsed = parser.pl(definition)?;
    let mut edits = BTreeMap::new();
    let mut fixed = String::new();
    let tree = loop {
        let error = match parsed {
            Ok(tree) => break tree,
            Err(error) => error,
        };
        let Some(target) = error
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix("\" is not a known variable"))
        else {
            return Some(Err(()));
        };

        // The standalone parser treats %ROWTYPE as a scalar. Retry with records,
        // then check their fields against the original relations.
        let previous = edits.len();
        for decl in declarations {
            if decl.matches_field(target)
                && let Some(relation) = decl.relation_id(catalog, routine)
            {
                edits.insert(decl.type_range.start, (decl, relation));
            }
        }
        if edits.len() == previous {
            return Some(Err(()));
        }
        let offset = unique_offset(definition, body)?;
        fixed.clear();
        fixed.reserve(definition.len());
        let mut cursor = 0;
        for (decl, _) in edits.values() {
            fixed.push_str(&definition[cursor..offset + decl.type_range.start]);
            fixed.push_str("record");
            fixed.extend(body[decl.type_range.clone()].matches(['\r', '\n']));
            cursor = offset + decl.type_range.end;
        }
        fixed.push_str(&definition[cursor..]);
        parsed = parser.pl(&fixed)?;
    };

    let datums = list(&tree[0]["PLpgSQL_function"]["datums"]);
    for (decl, relation) in edits.into_values() {
        let mut records = datums
            .iter()
            .filter_map(|datum| datum.get("PLpgSQL_rec"))
            .filter(|record| record["refname"] == decl.name);
        let record_id = records.next()?["dno"].as_u64().unwrap_or(0);
        if records.next().is_some() {
            return None;
        }
        for field in datums
            .iter()
            .filter_map(|datum| datum.get("PLpgSQL_recfield"))
            .filter(|field| field["recparentno"].as_u64().unwrap_or(0) == record_id)
        {
            if !catalog.relation_columns(relation).is_some_and(|columns| {
                columns
                    .iter()
                    .any(|column| column["name"] == field["fieldname"])
            }) {
                return Some(Err(()));
            }
        }
    }
    Some(Ok(tree))
}
