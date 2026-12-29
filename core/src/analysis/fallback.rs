use super::{AnalysisResult, Value, json};
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

const IDENT: &str = r#"(?:\"(?:[^\"]|\"\")*\"|[\pL_][\pL\pN_$]*)"#;
static MASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"--[^\r\n]*|/\*|(?:(?-u:\b)[Ee])?'|\$(?:[a-zA-Z_\x{0080}-\x{10FFFF}][a-zA-Z_0-9\x{0080}-\x{10FFFF}]*)?\$|"(?:[^"]|"")*"|[a-zA-Z_\x{0080}-\x{10FFFF}][a-zA-Z_0-9$\x{0080}-\x{10FFFF}]*"#).unwrap()
});
static TOKENS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"{IDENT}|[^\t\n\f\r ]")).unwrap());
static IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{IDENT}$")).unwrap());

fn mask(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut out = bytes.to_vec();
    let mut pos = 0;
    while let Some(m) = MASK.find_at(sql, pos) {
        let tok = m.as_str();
        let mut end = m.end();
        if tok == "/*" {
            let mut depth = 1usize;
            while end < bytes.len() && depth > 0 {
                if bytes[end..].starts_with(b"/*") {
                    depth += 1;
                    end += 2;
                } else if bytes[end..].starts_with(b"*/") {
                    depth -= 1;
                    end += 2;
                } else {
                    end += 1;
                }
            }
        } else if tok.ends_with('\'') {
            while end < bytes.len() {
                let c = bytes[end];
                end += 1;
                if c == b'\\' && tok.len() > 1 && end < bytes.len() {
                    end += 1;
                } else if c == b'\'' {
                    if bytes.get(end) == Some(&b'\'') {
                        end += 1;
                    } else {
                        break;
                    }
                }
            }
        } else if tok.starts_with('$') {
            end = sql[end..]
                .find(tok)
                .map_or(sql.len(), |i| end + i + tok.len());
        } else if !tok.starts_with("--") {
            pos = end;
            continue;
        }
        for b in &mut out[m.start()..end] {
            if !matches!(*b, b'\r' | b'\n') {
                *b = b' ';
            }
        }
        pos = end;
    }
    // Every removed token is replaced, byte for byte, with ASCII whitespace.
    String::from_utf8(out).expect("masking preserves valid UTF-8")
}

fn relation_kind(before: &[String]) -> Option<&'static str> {
    let before = if before.last().is_some_and(|s| s == "only") {
        &before[..before.len() - 1]
    } else {
        before
    };
    let ends = |suffix: &[&str]| {
        before.len() >= suffix.len() && before[before.len() - suffix.len()..] == *suffix
    };
    if ends(&["insert", "into"]) {
        Some("inserts")
    } else if ends(&["update"]) {
        Some("updates")
    } else if ends(&["delete", "from"]) || ends(&["truncate"]) || ends(&["truncate", "table"]) {
        Some("deletes")
    } else if ends(&["merge", "into"]) {
        Some("writes")
    } else if ends(&["is", "distinct", "from"]) || ends(&["is", "not", "distinct", "from"]) {
        None
    } else if ends(&["from"]) || ends(&["join"]) {
        Some("reads")
    } else {
        None
    }
}

fn folded(s: &str) -> String {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map_or_else(|| s.to_owned(), |s| s.replace("\"\"", "\""))
}

fn candidates<'c>(
    catalog: &super::query::Catalog<'c>,
    owner: &Value,
    parts: &[String],
    routine: bool,
) -> Option<Vec<(bool, &'c Value)>> {
    let name = parts.last()?.as_str();
    let rows: Vec<_> = if routine {
        catalog.calls().routines_named(name).collect()
    } else {
        catalog
            .relations()
            .by_name
            .get(name)
            .into_iter()
            .flatten()
            .map(|&row| (false, row))
            .collect()
    };
    if parts.len() == 2 {
        return Some(
            rows.into_iter()
                .filter(|(_, r)| r["schema"] == parts[0])
                .collect(),
        );
    }
    let Some(schemas) = super::query::search_path(owner) else {
        if !routine
            && (catalog.relations().catalog.contains(name)
                || rows.len() == 1 && catalog.relations().hidden.contains(name))
        {
            return Some(vec![]);
        }
        return Some(rows);
    };
    let mut selected = Vec::new();
    let mut visible = HashSet::new();
    for s in schemas {
        if routine {
            if s == "pg_temp" {
                continue;
            }
            if !catalog.can_search_routines(s) {
                return Some(vec![]);
            }
        } else if !catalog.can_search_relation(s, name) {
            return Some(vec![]);
        }
        for &(hidden, r) in &rows {
            if r["schema"] != s {
                continue;
            }
            if !routine {
                return Some(vec![(hidden, r)]);
            }
            if let Some(signature) = r["inputTypes"].as_str()
                && !visible.insert((r["kind"] == "p", signature))
            {
                continue;
            }
            if !selected.contains(&(hidden, r)) {
                selected.push((hidden, r));
            }
        }
    }
    Some(selected)
}

pub(super) fn analyze(
    catalog: &super::query::Catalog,
    r: &Value,
    result: &mut AnalysisResult,
) -> Option<()> {
    let body = mask(r["body"].as_str()?);
    let tokens: Vec<_> = TOKENS
        .find_iter(&body)
        .map(|m| {
            let s = m.as_str();
            if s.starts_with('"') {
                s.to_owned()
            } else {
                s.to_ascii_lowercase()
            }
        })
        .collect();
    let owner = r["id"].as_str()?;
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        if matches!(tok.as_str(), "only" | "table") || !IDENTIFIER.is_match(tok) {
            i += 1;
            continue;
        }
        let kind = relation_kind(&tokens[..i]);
        let mut parts = vec![folded(tok)];
        if tokens.get(i + 1).is_some_and(|v| v == ".")
            && tokens.get(i + 2).is_some_and(|s| IDENTIFIER.is_match(s))
        {
            i += 2;
            parts.push(folded(&tokens[i]));
        }
        let transition = parts.len() == 1 && r["transitionRelations"].get(&parts[0]).is_some();
        if let Some(kind) = kind
            && !(kind == "reads" && transition)
            && let [(_, row)] = candidates(catalog, r, &parts, false)?.as_slice()
        {
            result.edge(catalog, owner, kind, row["id"].as_str()?, "fallback");
        }
        if matches!(kind, None | Some("reads")) && tokens.get(i + 1).is_some_and(|v| v == "(") {
            let rows = candidates(catalog, r, &parts, true)?;
            if !rows.iter().any(|(hidden, _)| *hidden) {
                if let [(_, r)] = rows.as_slice() {
                    let id = r["id"].as_str()?;
                    if id != owner {
                        result.edge(catalog, owner, "calls", id, "fallback");
                    }
                } else if rows.len() > 1 {
                    let identifier = parts.join(".");
                    let ids: Vec<_> = rows.iter().map(|(_, r)| &r["id"]).collect();
                    result.diagnostics.push(
                        json!({"ownerId":owner,"reason":"ambiguous","identifier":identifier,
                        "snippet":format!("{identifier}(...)"),"candidateIds":ids}),
                    );
                }
            }
        }
        i += 1;
    }
    result.fallbacks += 1;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(body: &str, routines: Vec<(String, Value)>, transition: Value) -> AnalysisResult {
        let c = crate::catalog::Capture {
            snapshot: json!({"relationships":[],"objects":[
                {"id":"O","name":"orders","schema":"public","kind":"table"},
                {"id":"C","name":"customers","schema":"public","kind":"table"},
                {"id":"L","name":"Log \"from customers\"","schema":"Lab","kind":"table"},
                {"id":"U","name":"Ä","schema":"public","kind":"table"}
            ]}),
            version: 160000,
            metadata: routines,
        };
        let owner = json!({"id":"subject","body":body,"transitionRelations":transition});
        let mut ch = AnalysisResult::default();
        analyze(&crate::analysis::query::Catalog::new(&c), &owner, &mut ch).unwrap();
        ch
    }

    #[test]
    fn search_path_stops_at_uncaptured_schemas_but_calls_skip_pg_temp() {
        let mut capture = super::super::tests::fixture("plpgsql", "");
        capture.metadata[0].1["schema"] = json!("s");
        capture.metadata[0].1["name"] = json!("write_event");
        capture.snapshot["schemas"] = json!({"include":["s"],"exclude":["s"]});
        let catalog = super::super::query::Catalog::new(&capture);
        for (first, tables, calls) in [
            ("s", 1, 1),
            ("other", 0, 0),
            ("$user", 0, 0),
            ("pg_temp", 0, 1),
        ] {
            let owner = json!({"searchPath":[first,"s"]});
            let lookup = |name: &str, routine| {
                candidates(&catalog, &owner, &[name.into()], routine)
                    .unwrap()
                    .len()
            };
            assert_eq!(lookup("events", false), tables, "{first}");
            assert_eq!(lookup("write_event", true), calls, "{first}");
        }
    }

    #[test]
    fn masks_literals_comments_and_quoted_aliases() {
        let change = run(
            r#"/* outer /* nested */ FROM customers */ SELECT E'can\'t FROM customers',
            $Ä_tag$FROM customers$Ä_tag$, 1 AS latest$revision$, 1 AS "from customers" FROM orders"#,
            vec![],
            Value::Null,
        );
        assert_eq!(change.fallbacks, 1);
        assert_eq!(change.edges.len(), 1);
        assert_eq!(change.edges[0]["id"], "reads|subject|O");
        assert_eq!(change.edges[0]["provenance"], "fallback");
    }

    #[test]
    fn resolves_lexical_operations_and_call_ambiguity() {
        let metadata = vec![
            (
                "routine".into(),
                json!({"id":"over2","name":"run","schema":"Lab","kind":"p"}),
            ),
            (
                "routine".into(),
                json!({"id":"over1","name":"run","schema":"Lab","kind":"f"}),
            ),
        ];
        let change = run(
            r#"INSERT INTO "Lab"."Log ""from customers""" SELECT "Lab".run(1) FROM orders;
        UPDATE ONLY PUBLIC.Ä SET val=1; DELETE FROM ONLY customers; SELECT id IS NOT DISTINCT FROM customers FROM orders;"#,
            metadata,
            json!({"orders":"C"}),
        );
        let keys: Vec<_> = change
            .edges
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            keys,
            [
                "inserts|subject|L",
                "updates|subject|U",
                "deletes|subject|C"
            ]
        );
        assert_eq!(
            change.diagnostics,
            [
                json!({"ownerId":"subject","reason":"ambiguous","identifier":"Lab.run","snippet":"Lab.run(...)","candidateIds":["over1","over2"]})
            ]
        );
    }
}
