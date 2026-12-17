use super::{Capture, Parser, Value, array, text};
use std::cell::OnceCell;
use std::collections::HashMap;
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

pub(super) struct RowTypes<'c> {
    capture: &'c Capture,
    first: OnceCell<(String, Candidates<'c>)>,
    all: OnceCell<HashMap<&'c str, Candidates<'c>>>,
}

#[derive(Default)]
struct Candidates<'c> {
    rows: Vec<&'c Value>,
    shadowed: bool,
}

impl<'c> RowTypes<'c> {
    pub(super) fn new(c: &'c Capture) -> Self {
        Self {
            capture: c,
            first: OnceCell::new(),
            all: OnceCell::new(),
        }
    }

    fn entries(&self) -> impl Iterator<Item = (&'c str, Option<&'c Value>)> {
        self.capture
            .metadata
            .iter()
            .filter_map(|(kind, row)| match kind.as_str() {
                "rowtype_relation" => Some((row["name"].as_str()?, Some(row))),
                "hidden_relation" | "catalog_relation" => Some((row.as_str()?, None)),
                _ => None,
            })
    }

    fn candidates(&self, name: &str) -> Option<&Candidates<'c>> {
        // A single type needs just one scan, even for thousands of locals.
        // Build the full index only once a second type is requested.
        let (first, rows) = self.first.get_or_init(|| {
            let mut rows = Candidates::default();
            for (key, row) in self.entries() {
                if key == name {
                    rows.add(row);
                }
            }
            (name.to_owned(), rows)
        });
        if first == name {
            return Some(rows);
        }
        self.all
            .get_or_init(|| {
                let mut index = HashMap::<_, Candidates>::new();
                for (key, row) in self.entries() {
                    index.entry(key).or_default().add(row);
                }
                index
            })
            .get(name)
    }

    pub(super) fn resolve(&self, r: &Value, d: &Declaration) -> Option<String> {
        let name = d.typ.last()?.as_str();
        let candidates = self.candidates(name)?;
        let mut rows = candidates
            .rows
            .iter()
            .copied()
            .filter(|v| d.typ.len() == 1 || v["schema"] == d.typ[0]);
        if d.percent && d.typ.len() == 1 && candidates.shadowed {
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
                if let Some(v) = rows.clone().find(|row| row["schema"] == schema) {
                    return v["relation"]
                        .as_str()
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned);
                }
            }
            return None;
        }
        let row = rows.next()?;
        let rel = text(row, "relation");
        (rows.next().is_none() && !rel.is_empty()).then(|| rel.to_owned())
    }
}

impl<'c> Candidates<'c> {
    fn add(&mut self, row: Option<&'c Value>) {
        match row {
            Some(row) => self.rows.push(row),
            None => self.shadowed = true,
        }
    }
}

#[test]
fn row_types_respect_schema_visibility_and_ambiguity() {
    let mut cap = super::super::tests::fixture("plpgsql", "");
    for (schema, id) in [("s", "r1"), ("other", "r2")] {
        cap.metadata.push((
            "rowtype_relation".into(),
            serde_json::json!({"schema":schema,"name":"events","relation":id}),
        ));
    }
    let body = "DECLARE a events%ROWTYPE; b s.events%ROWTYPE; c bigint; BEGIN NULL; END";
    let decls = scan(body, &Parser::new().scan(body).unwrap()).unwrap();
    let mut routine = cap.metadata[0].1.clone();
    let types = RowTypes::new(&cap);
    assert_eq!(types.resolve(&routine, &decls[2]), None);
    assert_eq!(types.resolve(&routine, &decls[0]), None);
    routine["searchPath"] = serde_json::json!(["other", "s"]);
    assert_eq!(types.resolve(&routine, &decls[0]).as_deref(), Some("r2"));
    routine["searchPath"] = serde_json::json!(["$user", "s"]);
    assert_eq!(types.resolve(&routine, &decls[0]), None);
    cap.metadata
        .push(("hidden_relation".into(), "events".into()));
    routine["searchPath"] = serde_json::json!(["s"]);
    let types = RowTypes::new(&cap);
    assert_eq!(types.resolve(&routine, &decls[0]), None);
    assert_eq!(types.resolve(&routine, &decls[1]).as_deref(), Some("r1"));
}

pub(super) fn parse<'c>(
    c: &'c Capture,
    types: &RowTypes<'c>,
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
                    if let Some(id) = types.resolve(r, d) {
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
