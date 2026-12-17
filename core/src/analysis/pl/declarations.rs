use super::{Capture, Parser, Value, array, text};
use std::ops::Range;

pub(super) struct Declaration {
    pub line: usize,
    pub block: usize,
    pub name: String,
    pub label: Option<String>,
    pub typ: Vec<String>,
    pub percent: bool,
    pub typ_range: Range<usize>,
    pub initializer: Option<Range<usize>>,
    pub alias: Option<String>,
}

pub(super) fn ident(raw: &str) -> Option<String> {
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
            ident(word(i - 2))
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
            let name = ident(word(i))?;
            i += 1;
            if word(i).eq_ignore_ascii_case("constant") {
                i += 1;
            }
            let start = spans.get(i)?[0];
            let mut typ = vec![ident(word(i))?];
            i += 1;
            if word(i) == "." {
                typ.push(ident(word(i + 1))?);
                i += 2;
            }
            let percent = word(i) == "%" && word(i + 1).eq_ignore_ascii_case("rowtype");
            if percent {
                i += 2;
            }
            let end = spans.get(i - 1)?[1];
            let alias = if typ == ["alias"] && word(i).eq_ignore_ascii_case("for") {
                Some(ident(word(i + 1)).unwrap_or_else(|| word(i + 1).to_owned()))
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
                block: 0,
                label: label.clone(),
                typ,
                percent,
                typ_range: start..end,
                initializer: init.map(|s| s..semi),
                alias,
            });
            i += 1;
        }
        let line = line_at(spans.get(i)?[0]);
        for d in &mut out[group..] {
            d.block = line;
        }
    }
    Some(out)
}

pub(super) fn row_relation(c: &Capture, r: &Value, d: &Declaration) -> Option<String> {
    let name = d.typ.last()?;
    let mut rows: Vec<_> = c
        .metadata
        .iter()
        .filter(|(k, v)| {
            k == "rowtype_relation"
                && v["name"] == *name
                && (d.typ.len() == 1 || v["schema"] == d.typ[0])
        })
        .map(|(_, v)| v)
        .collect();
    if d.percent
        && d.typ.len() == 1
        && c.metadata
            .iter()
            .any(|(k, v)| matches!(k.as_str(), "hidden_relation" | "catalog_relation") && v == name)
    {
        return None;
    }
    if d.typ.len() == 1 && r["searchPath"].is_array() {
        let mut path = vec!["pg_catalog"];
        if array(&r["searchPath"]).iter().any(|v| v == "pg_catalog") {
            path.clear();
        }
        path.extend(array(&r["searchPath"]).iter().filter_map(Value::as_str));
        for schema in path {
            if matches!(schema, "$user" | "pg_temp") {
                return None;
            }
            if let Some(v) = rows.iter().find(|row| row["schema"] == schema) {
                return v["relation"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned);
            }
        }
        return None;
    }
    if rows.len() != 1 {
        return None;
    }
    let row = rows.pop()?;
    let rel = text(row, "relation");
    (!rel.is_empty()).then(|| rel.to_owned())
}

pub(super) fn parse(
    c: &Capture,
    r: &Value,
    parser: &mut Parser,
    decls: &[Declaration],
) -> Option<Result<Value, ()>> {
    let def = r["definition"].as_str()?;
    let body = r["body"].as_str()?;
    let mut parse = parser.pl_error(def);
    let mut edits = Vec::<(&Declaration, String)>::new();
    loop {
        match parse {
            Ok(tree) => {
                let f = &tree[0]["PLpgSQL_function"];
                let datums = array(&f["datums"]);
                for (d, relation) in edits {
                    let mut records = datums
                        .iter()
                        .filter(|v| v["PLpgSQL_rec"]["refname"] == d.name);
                    let no = records.next()?["PLpgSQL_rec"]["dno"].as_u64().unwrap_or(0);
                    if records.next().is_some() {
                        return None;
                    }
                    for field in datums
                        .iter()
                        .filter_map(|v| v.get("PLpgSQL_recfield"))
                        .filter(|f| f["recparentno"].as_u64().unwrap_or(0) == no)
                    {
                        if !array(&c.snapshot["columns"]).iter().any(|col| {
                            col["objectId"] == relation && col["name"] == field["fieldname"]
                        }) {
                            return Some(Err(()));
                        }
                    }
                }
                return Some(Ok(tree));
            }
            Err(error) => {
                if error == "native parser unavailable" {
                    return None;
                }
                let Some(target) = error
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix("\" is not a known variable"))
                else {
                    return Some(Err(()));
                };
                let count = edits.len();
                for d in decls {
                    if edits
                        .iter()
                        .any(|(old, _)| old.typ_range.start == d.typ_range.start)
                    {
                        continue;
                    }
                    let mut suffix = target;
                    if let Some(label) = &d.label
                        && let Some(s) = target.strip_prefix(&format!("{label}."))
                    {
                        suffix = s;
                    }
                    if !suffix.starts_with(&format!("{}.", d.name)) {
                        continue;
                    }
                    if let Some(id) = row_relation(c, r, d) {
                        edits.push((d, id));
                    }
                }
                if edits.len() == count {
                    return Some(Err(()));
                }
                let offset = def.find(body).filter(|i| Some(*i) == def.rfind(body))?;
                edits.sort_by_key(|(d, _)| d.typ_range.start);
                let mut fixed = def.to_owned();
                for (d, _) in edits.iter().rev() {
                    let range = offset + d.typ_range.start..offset + d.typ_range.end;
                    let mut record = "record".to_owned();
                    record.extend(
                        fixed[range.clone()]
                            .chars()
                            .filter(|c| matches!(c, '\n' | '\r')),
                    );
                    fixed.replace_range(range, &record);
                }
                parse = parser.pl_error(&fixed);
            }
        }
    }
}
