use super::{Capture, Changes, Parser, Value, json};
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

struct Lookup<'a> {
    capture: &'a Capture,
    routine: &'a Value,
    routines: Vec<(bool, &'a Value)>,
}

impl<'a> Lookup<'a> {
    fn new(c: &'a Capture, r: &'a Value) -> Self {
        let mut routines: Vec<_> = c
            .metadata
            .iter()
            .filter(|(k, _)| k == "routine")
            .map(|(_, r)| (false, r))
            .collect();
        routines.sort_by_key(|(_, r)| r["id"].as_str());
        routines.extend(
            c.metadata
                .iter()
                .filter(|(k, _)| k == "catalog_overload")
                .map(|(_, r)| (true, r)),
        );
        Self {
            capture: c,
            routine: r,
            routines,
        }
    }

    fn candidates(&self, parts: &[String], routine: bool) -> Option<Vec<(bool, &Value)>> {
        let name = parts.last()?;
        let c = self.capture;
        let rows: Vec<_> = if routine {
            self.routines
                .iter()
                .copied()
                .filter(|(_, r)| r["name"] == *name)
                .collect()
        } else {
            c.snapshot["objects"]
                .as_array()?
                .iter()
                .filter(|o| {
                    o["name"] == *name
                        && matches!(
                            o["kind"].as_str(),
                            Some("table" | "view" | "matview" | "foreign")
                        )
                })
                .map(|o| (false, o))
                .collect()
        };
        if parts.len() == 2 {
            return Some(
                rows.into_iter()
                    .filter(|(_, r)| r["schema"] == parts[0])
                    .collect(),
            );
        }
        let inventory = |key: &str| c.metadata.iter().any(|(k, r)| k == key && r == name);
        let Some(path) = self.routine["searchPath"].as_array() else {
            if !routine
                && (inventory("catalog_relation")
                    || rows.len() == 1 && inventory("hidden_relation"))
            {
                return Some(vec![]);
            }
            return Some(rows);
        };
        let mut schemas = Vec::new();
        if !path.iter().any(|v| v == "pg_catalog") {
            schemas.push("pg_catalog");
        }
        schemas.extend(path.iter().filter_map(Value::as_str));
        let mut selected = Vec::new();
        let mut visible = HashSet::new();
        let include = c.snapshot["schemas"]["include"].as_array();
        let exclude = c.snapshot["schemas"]["exclude"].as_array();
        let has_overloads = self.routines.iter().any(|(hidden, _)| *hidden);
        for s in schemas {
            if routine && s == "pg_temp" {
                continue;
            }
            let filtered = if let Some(include) = include {
                !include.iter().any(|v| v == s)
            } else {
                s.starts_with("pg_")
                    || s == "information_schema"
                    || exclude.is_some_and(|xs| xs.iter().any(|v| v == s))
            };
            if s == "$user"
                || !routine && s == "pg_catalog" && inventory("catalog_relation")
                || (!routine || !has_overloads) && s != "pg_catalog" && (s == "pg_temp" || filtered)
            {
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
}

pub(super) fn analyze(
    c: &Capture,
    _p: &mut Parser,
    r: &Value,
    changes: &mut Changes,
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
    let lookup = Lookup::new(c, r);
    let owner = r["id"].as_str()?;
    let mut seen: HashSet<_> = c.snapshot["relationships"]
        .as_array()?
        .iter()
        .chain(&changes.edges)
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    let mut edge = |kind: &str, target: &str| {
        let id = format!("{kind}|{owner}|{target}");
        if seen.insert(id.clone()) {
            changes.edges.push(
                json!({"id":id,"kind":kind,"source":owner,"target":target,"provenance":"fallback"}),
            );
        }
    };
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
            && let [(_, row)] = lookup.candidates(&parts, false)?.as_slice()
        {
            edge(kind, row["id"].as_str()?);
        }
        if matches!(kind, None | Some("reads")) && tokens.get(i + 1).is_some_and(|v| v == "(") {
            let rows = lookup.candidates(&parts, true)?;
            if !rows.iter().any(|(hidden, _)| *hidden) {
                if let [(_, r)] = rows.as_slice() {
                    let id = r["id"].as_str()?;
                    if id != owner {
                        edge("calls", id);
                    }
                } else if rows.len() > 1 {
                    let identifier = parts.join(".");
                    let ids: Vec<_> = rows.iter().map(|(_, r)| &r["id"]).collect();
                    changes.diagnostics.push(
                        json!({"ownerId":owner,"reason":"ambiguous","identifier":identifier,
                        "snippet":format!("{identifier}(...)"),"candidateIds":ids}),
                    );
                }
            }
        }
        i += 1;
    }
    changes.fallbacks += 1;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(body: &str, routines: Vec<(String, Value)>, transition: Value) -> Changes {
        let c = Capture {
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
        let mut ch = Changes::default();
        analyze(&c, &mut Parser::new(), &owner, &mut ch).unwrap();
        ch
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
