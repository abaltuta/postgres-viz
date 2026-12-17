use super::{Changes, evidence::EvidenceSource, parser::Parser, query};
use crate::catalog::{Capture, CaptureData};
use crate::wire::value::JsonValue;
use serde_json::{Value, json};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::keywords::Keyword;
use sqlparser::tokenizer::{Location, Token, Tokenizer, Whitespace};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
#[cfg(test)]
#[path = "../../bench/inserts.rs"]
mod bench;
#[cfg(test)]
#[path = "../../bench/declarations.rs"]
mod declaration_bench;
#[path = "fallback.rs"]
mod fallback;
#[path = "pl/mod.rs"]
mod pl;

struct Lexeme {
    token: Token,
    range: Range<usize>,
}

fn tokens(body: &str) -> Option<Vec<Lexeme>> {
    // PL source matching uses LF lines. Send other line endings, compiler
    // directives, and bodies with comments through the general analyzer.
    if body.contains('\r') {
        return None;
    }
    let spans = Tokenizer::new(&PostgreSqlDialect {}, body)
        .tokenize_with_location()
        .ok()?;
    let mut result = Vec::new();
    let mut chars = body.chars();
    let mut current = Location::new(1, 1);
    let mut offset = |want: Location| {
        while current < want {
            if chars.next()? == '\n' {
                current.line += 1;
                current.column = 1;
            } else {
                current.column += 1;
            }
        }
        (current == want).then_some(body.len() - chars.as_str().len())
    };
    for t in spans {
        let range = offset(t.span.start)?..offset(t.span.end)?;
        match t.token {
            Token::Whitespace(Whitespace::Space | Whitespace::Tab | Whitespace::Newline)
                if body[range.clone()]
                    .bytes()
                    .all(|c| matches!(c, b' ' | b'\t' | b'\n')) => {}
            Token::Whitespace(_) => return None,
            token => result.push(Lexeme { token, range }),
        }
    }
    Some(result)
}

fn keyword(t: &Lexeme, k: &str) -> bool {
    matches!(&t.token,Token::Word(w) if w.quote_style.is_none() && w.value.eq_ignore_ascii_case(k))
}

fn identifier(t: &Lexeme) -> Option<String> {
    let Token::Word(w) = &t.token else {
        return None;
    };
    if w.value.is_empty() || w.value.len() > 63 {
        return None;
    }
    match w.quote_style {
        Some('"') => Some(w.value.clone()),
        None if w.keyword == Keyword::NoKeyword && w.value.is_ascii() => {
            Some(w.value.to_ascii_lowercase())
        }
        _ => None,
    }
}

fn scalar(t: &Lexeme, input_count: u64) -> bool {
    match &t.token {
        Token::Placeholder(slot) => slot
            .strip_prefix('$')
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n > 0 && u64::from(n) <= input_count),
        Token::SingleQuotedString(s) => !s.contains('\\'),
        Token::Number(n, false) => n.len() < 100 && n.bytes().all(|c| c.is_ascii_digit()),
        _ => ["true", "false", "null", "current_timestamp", "current_date"]
            .iter()
            .any(|k| keyword(t, k)),
    }
}

fn scalar_type(oid: &Value) -> bool {
    // Plain built-in types recognized by the isolated PL compiler.
    matches!(
        oid.as_str(),
        Some(
            "16" | "20"
                | "21"
                | "23"
                | "25"
                | "700"
                | "701"
                | "1043"
                | "1082"
                | "1114"
                | "1184"
                | "1700"
                | "2278"
        )
    )
}

struct Catalog<'a> {
    relations: HashMap<(&'a str, &'a str), &'a str>,
    columns: HashMap<(&'a str, &'a str), &'a str>,
    standard_dependencies: HashSet<&'a str>,
}

impl<'a> Catalog<'a> {
    fn new(snapshot: &'a impl JsonValue) -> Option<Self> {
        let mut relations = HashMap::new();
        for o in snapshot["objects"].as_array()? {
            if matches!(
                o["kind"].as_str(),
                Some("table" | "foreign" | "view" | "matview")
            ) {
                relations.insert(
                    (o["schema"].as_str()?, o["name"].as_str()?),
                    o["id"].as_str()?,
                );
            }
        }
        let columns = snapshot["columns"]
            .as_array()?
            .iter()
            .map(|c| {
                Some((
                    (c["objectId"].as_str()?, c["name"].as_str()?),
                    c["id"].as_str()?,
                ))
            })
            .collect::<Option<_>>()?;
        let standard_dependencies = snapshot["relationships"]
            .as_array()?
            .iter()
            .filter(|r| {
                r["provenance"].as_str() == Some("catalog")
                    && matches!(r["kind"].as_str(), Some("depends-on" | "calls"))
            })
            .filter_map(|r| r["source"].as_str())
            .collect();
        Some(Self {
            relations,
            columns,
            standard_dependencies,
        })
    }
}

struct InsertTarget<'a> {
    id: &'a str,
    range: Range<usize>,
}

// Accept exactly one VALUES row of scalar constants and positional slots.
fn insert<'a>(stmt: &[Lexeme], catalog: &Catalog<'a>, slots: u64) -> Option<Vec<InsertTarget<'a>>> {
    let [insert, into, schema, dot, table, open, rest @ ..] = stmt else {
        return None;
    };
    if !keyword(insert, "insert")
        || !keyword(into, "into")
        || dot.token != Token::Period
        || open.token != Token::LParen
    {
        return None;
    }
    let relation = *catalog
        .relations
        .get(&(identifier(schema)?.as_str(), identifier(table)?.as_str()))?;
    let mut toks = rest.iter();
    let mut targets = Vec::new();
    loop {
        let token = toks.next()?;
        let id = *catalog
            .columns
            .get(&(relation, identifier(token)?.as_str()))?;
        targets.push(InsertTarget {
            id,
            range: token.range.clone(),
        });
        match toks.next()?.token {
            Token::Comma => (),
            Token::RParen => break,
            _ => return None,
        }
    }
    if !keyword(toks.next()?, "values") || toks.next()?.token != Token::LParen {
        return None;
    }
    for i in 0..targets.len() {
        if i > 0 && toks.next()?.token != Token::Comma {
            return None;
        }
        if !scalar(toks.next()?, slots) {
            return None;
        }
    }
    (toks.next()?.token == Token::RParen && toks.next().is_none()).then_some(targets)
}

fn statement(tokens: &[Lexeme], pl: bool) -> Option<&[Lexeme]> {
    let tokens = if tokens.last()?.token == Token::SemiColon {
        &tokens[..tokens.len() - 1]
    } else {
        tokens
    };
    if !pl {
        return Some(tokens);
    }
    let [begin, rest @ .., semi, end] = tokens else {
        return None;
    };
    (keyword(begin, "begin") && keyword(end, "end") && semi.token == Token::SemiColon)
        .then_some(rest)
}

pub(super) fn analyze(catalog: &query::Catalog, parser: &mut Parser) -> Option<Changes> {
    let capture = catalog.capture;
    let mut pl_batch = pl::Batch::default();
    let mut sql_edges = query::AddedEdges::default();
    analyze_with(capture, |r, changes, seen| {
        if r["hasSQLBody"] == true {
            query::standard(catalog, parser, r, changes, &mut sql_edges)?;
        } else if r["language"] == "plpgsql" {
            pl::analyze(catalog, parser, r, changes, &mut pl_batch, seen)?;
        } else if query::routine(catalog, parser, r, changes, &mut sql_edges).is_none() {
            if !parser.sql_rejected(r["body"].as_str()?)? {
                return None;
            }
            fallback::analyze(capture, parser, r, changes)?;
        }
        Some(())
    })
}

pub(super) fn analyze_simple(capture: &CaptureData<impl JsonValue>) -> Option<Changes> {
    analyze_with(capture, |_, _, _| None)
}

fn analyze_with(
    capture: &CaptureData<impl JsonValue>,
    mut complex: impl FnMut(&Value, &mut Changes, &HashSet<String>) -> Option<()>,
) -> Option<Changes> {
    let mut routines: Vec<_> = capture
        .metadata
        .iter()
        .filter(|(k, r)| {
            k == "routine" && matches!(r["language"].as_str(), Some("sql" | "plpgsql"))
        })
        .map(|(_, r)| r)
        .collect();
    if routines.is_empty() {
        return Some(Changes::default());
    }
    routines.sort_by_key(|r| r["id"].as_str());
    let catalog = Catalog::new(&capture.snapshot)?;
    let mut changes = Changes::default();
    let mut seen: HashSet<String> = capture.snapshot["relationships"]
        .as_array()?
        .iter()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    for r in routines {
        if r["hasSQLBody"] == true {
            if catalog.standard_dependencies.contains(r["id"].as_str()?)
                || r["argRelations"].as_array()?.iter().any(|v| v != "")
            {
                complex(r, &mut changes, &seen)?;
            }
        } else if simple(r, &catalog, &mut changes, &mut seen).is_none() {
            complex(r, &mut changes, &seen)?;
        }
    }
    Some(changes)
}

fn simple(
    r: &Value,
    catalog: &Catalog<'_>,
    changes: &mut Changes,
    seen: &mut HashSet<String>,
) -> Option<()> {
    let edges = &mut changes.edges;
    let proofs = &mut changes.proofs;
    let owner = r["id"].as_str()?;
    if r["argRelations"].as_array()?.iter().any(|v| v != "") {
        return None;
    }
    if !r["argTypes"].as_array()?.iter().all(scalar_type)
        || !scalar_type(&r["returnType"])
        || !r["argModes"].is_null()
        || r["setReturning"] == true
    {
        return None;
    }
    let slots = r["inputCount"].as_u64()?;
    let pl = r["language"] == "plpgsql";
    let body = r["body"].as_str()?;
    let toks = tokens(body)?;
    let stmt = statement(&toks, pl)?;
    if let [op, value] = stmt
        && keyword(op, if pl { "return" } else { "select" })
        && scalar(value, slots)
    {
        if pl && (r["kind"] != "f" || r["returnType"] == "2278") {
            return None;
        }
        return Some(());
    }
    let targets = insert(stmt, catalog, slots)?;
    let def = r["definition"].as_str()?;
    let stmt_start = stmt.first()?.range.start;
    let stmt_end = stmt.last()?.range.end;
    let source = if pl {
        &body[stmt_start..stmt_end]
    } else {
        body
    };
    let delta = if pl { stmt_start } else { 0 };
    let evidence = EvidenceSource::new(source, def);
    for target in targets {
        let id = format!("inserts|{owner}|{}", target.id);
        if seen.insert(id.clone()) {
            edges.push(json!({"id":id,"kind":"inserts","source":owner,"target":target.id,"provenance":"parsed"}));
        }
        let at = target.range.start - delta;
        let snippet = evidence.snippet(at);
        let mut proof = json!({"id":format!("e{}",proofs.len()),"ownerId":owner,"relationshipId":id,"provenance":"parsed","snippet":snippet});
        if let Some(start) = evidence.position(at) {
            proof["start"] = json!(start);
            proof["end"] = json!(start + body[target.range].encode_utf16().count());
        }
        proofs.push(proof);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(capture: &Capture) -> Option<(Vec<Value>, Vec<Value>)> {
        let changes = super::analyze(&query::Catalog::new(capture), &mut Parser::new())?;
        Some((changes.edges, changes.proofs))
    }

    #[test]
    #[ignore = "requires a catalog capture and a Go snapshot from the same database"]
    fn differential_plpgsql() {
        let dir = std::path::PathBuf::from(std::env::var("PGVIZ_PARITY_FIXTURES").unwrap());
        let mut errors = Vec::new();
        let mut fixtures = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                if path.join("input.json").is_file() && path.join("go.json").is_file() {
                    return Some(format!("{}/", path.file_name()?.to_str()?));
                }
                path.file_name()?
                    .to_str()?
                    .strip_suffix(".input.json")
                    .map(|s| format!("{s}."))
            })
            .collect::<Vec<_>>();
        fixtures.sort();
        assert!(!fixtures.is_empty());
        for f in fixtures {
            let load = |ext: &str| {
                serde_json::from_slice::<Value>(
                    &std::fs::read(dir.join(format!("{f}{ext}.json"))).unwrap(),
                )
                .unwrap()
            };
            let (snapshot, version, metadata) = serde_json::from_value(load("input")).unwrap();
            let c = Capture {
                deferred: Default::default(),
                snapshot,
                version,
                metadata,
            };
            let go = load("go");
            let prior = c.snapshot["relationships"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| &e["id"])
                .collect::<Vec<_>>();
            let mut parser = Parser::for_version(c.version);
            let catalog = query::Catalog::new(&c);
            for (_, r) in c
                .metadata
                .iter()
                .filter(|(k, r)| k == "routine" && r["language"] == "plpgsql")
            {
                let mut changes = Changes::default();
                let seen = prior
                    .iter()
                    .filter_map(|id| id.as_str().map(str::to_owned))
                    .collect();
                if pl::analyze(
                    &catalog,
                    &mut parser,
                    r,
                    &mut changes,
                    &mut pl::Batch::default(),
                    &seen,
                )
                .is_none()
                {
                    errors.push(format!("unsupported {f}.{}", r["name"]));
                    continue;
                }
                let expected_edges = go["relationships"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["source"] == r["id"] && !prior.contains(&&e["id"]))
                    .cloned()
                    .collect::<Vec<_>>();
                let expected_proofs = go["evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["ownerId"] == r["id"] && e["snippet"] != "")
                    .cloned()
                    .enumerate()
                    .map(|(i, mut e)| {
                        e["id"] = json!(format!("e{i}"));
                        e
                    })
                    .collect::<Vec<_>>();
                let diagnostics = go["diagnostics"]["unresolved"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|d| d["ownerId"] == r["id"])
                    .cloned()
                    .collect::<Vec<_>>();
                let mut equal = true;
                for (k, a, b) in [
                    ("edges", changes.edges, expected_edges),
                    ("evidence", changes.proofs, expected_proofs),
                    ("diagnostics", changes.diagnostics, diagnostics),
                ] {
                    if a != b {
                        let at = (0..a.len().max(b.len()))
                            .find(|i| a.get(*i) != b.get(*i))
                            .unwrap();
                        errors.push(format!(
                            "{f}.{} {k}[{at}]: {:?} want {:?}",
                            r["name"],
                            a.get(at),
                            b.get(at)
                        ));
                        equal = false;
                    }
                }
                if equal {
                    eprintln!("matched {f}.{}", r["name"]);
                }
            }
        }
        assert!(errors.is_empty(), "{}", errors.join("\n"));
    }

    #[test]
    fn trigger_values_read_the_event_table_before_the_insert_targets() {
        let body =
            "\nBEGIN\n INSERT INTO s.events(actor) VALUES (NEW.\"key\");\n RETURN NEW;\nEND;\n";
        let definition =
            format!("CREATE FUNCTION s.capture() RETURNS trigger LANGUAGE plpgsql AS $$ {body} $$");
        let capture = Capture {
            deferred: Default::default(),
            version: 160000,
            metadata: vec![(
                "routine".into(),
                json!({"id":"f","schema":"s","name":"capture","kind":"f",
            "argRelations":[],"argTypes":[],"inputCount":0,"returnType":"2279","returns":"trigger",
            "language":"plpgsql","body":body,"definition":definition}),
            )],
            snapshot: json!({"objects":[{"id":"a","schema":"s","name":"origin","kind":"table"},
            {"id":"b","schema":"s","name":"events","kind":"table"},
            {"id":"tr","parentId":"a","kind":"trigger"},{"id":"f","kind":"function"}],
            "columns":[{"id":"ca","objectId":"a","name":"key","position":1},{"id":"cb","objectId":"b","name":"actor","position":1}],
            "relationships":[{"id":"executes|tr|f","kind":"executes","source":"tr","target":"f"}],"evidence":[]}),
        };
        let (edges, proofs) = analyze(&capture).unwrap();
        assert_eq!(
            edges
                .iter()
                .map(|e| e["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["reads|f|ca", "inserts|f|cb"]
        );
        assert_eq!(proofs.len(), 2);
        for (proof, needle) in proofs.iter().zip(["NEW.\"key\"", "actor"]) {
            let start = definition.find(needle).unwrap();
            assert_eq!(proof["start"], start as u64);
            assert_eq!(proof["end"], (start + needle.len()) as u64);
            assert_eq!(
                proof["snippet"],
                "INSERT INTO s.events(actor) VALUES (NEW.\"key\")"
            );
        }
    }

    pub(super) fn fixture(lang: &str, body: &str) -> Capture {
        let definition =
            format!("CREATE PROCEDURE s.log_event(bigint) LANGUAGE {lang} AS $body$ {body} $body$");
        Capture {
            deferred: Default::default(),
            version: 160000,
            metadata: vec![(
                "routine".into(),
                json!({
                    "id":"f2","kind":"p","argRelations":[""],"argTypes":["20"],"inputCount":1,"returnType":"2278",
                    "language":lang,"body":body,"definition":definition,"hasSQLBody":false
                }),
            )],
            snapshot: json!({"objects":[{"id":"r1","schema":"s","name":"events","kind":"table"}],
                   "columns":[{"id":"c1","objectId":"r1","name":"when"},{"id":"c2","objectId":"r1","name":"actor"}],
                   "relationships":[],"evidence":[]}),
        }
    }
    #[test]
    fn shadowed_declarations_preserve_lines_and_block_bindings() {
        let body = "DECLARE\n a bigint; b text;\nBEGIN\n DECLARE a text;\n BEGIN PERFORM actor FROM s.events; END;\n INSERT INTO s.events(actor) VALUES (a);\nEND";
        let mut parser = Parser::new();
        let cap = fixture("plpgsql", body);
        let changes = super::analyze(&query::Catalog::new(&cap), &mut parser).unwrap();
        assert_eq!(changes.fallbacks, 0);
        assert_eq!(changes.edges.len(), 2);
        assert_eq!(changes.edges[0]["id"], "reads|f2|c2");
        assert_eq!(changes.edges[1]["id"], "inserts|f2|c2");
    }

    #[test]
    fn insert_snippets_and_ranges_follow_each_target_line() {
        let body = "BEGIN\n INSERT  INTO s.events(\t\"when\",\n  \"名𐐀\",  actor) VALUES (CURRENT_TIMESTAMP, $1, $1);\nEND";
        let mut cap = fixture("plpgsql", body);
        cap.snapshot["columns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"c3","objectId":"r1","name":"名𐐀"}));
        let def = cap.metadata[0].1["definition"].as_str().unwrap().to_owned();
        let units: Vec<_> = def.encode_utf16().collect();
        let changes = analyze_simple(&cap).unwrap();
        assert_eq!(changes.proofs.len(), 3);
        assert_eq!(
            changes.proofs[0]["snippet"],
            "INSERT INTO s.events( \"when\","
        );
        assert_eq!(
            changes.proofs[1]["snippet"],
            "\"名𐐀\", actor) VALUES (CURRENT_TIMESTAMP, $1, $1)"
        );
        assert_eq!(changes.proofs[1]["snippet"], changes.proofs[2]["snippet"]);
        for (proof, expected) in changes.proofs.iter().zip(["\"when\"", "\"名𐐀\"", "actor"]) {
            let start = proof["start"].as_u64().unwrap() as usize;
            let end = proof["end"].as_u64().unwrap() as usize;
            assert_eq!(String::from_utf16(&units[start..end]).unwrap(), expected);
        }
        cap.metadata[0].1["definition"] = format!("{def} {def}").into();
        for proof in analyze_simple(&cap).unwrap().proofs {
            assert!(proof.get("start").is_none() && proof.get("end").is_none());
        }
    }

    #[test]
    fn insert_evidence_uses_deparsed_body_and_original_utf16_offsets() {
        let stmt = r#"INSERT INTO s.events("when", actor) VALUES (CURRENT_TIMESTAMP, $1)"#;
        for language in ["sql", "plpgsql"] {
            let body = if language == "sql" {
                format!("\n{stmt};\n")
            } else {
                format!("\nBEGIN\n {stmt};\nEND;\n")
            };
            let cap = fixture(language, &body);
            let (edges, proofs) = analyze(&cap).unwrap();
            assert_eq!(edges.len(), 2);
            assert_eq!(proofs.len(), 2);
            assert_eq!(edges[1]["id"], "inserts|f2|c2");
            let want_snippet = if language == "sql" {
                format!("{stmt};")
            } else {
                stmt.to_owned()
            };
            assert_eq!(proofs[0]["snippet"], want_snippet);
            let def = cap.metadata[0].1["definition"].as_str().unwrap();
            let words: Vec<_> = def.encode_utf16().collect();
            let a = proofs[0]["start"].as_u64().unwrap() as usize;
            let b = proofs[0]["end"].as_u64().unwrap() as usize;
            assert_eq!(String::from_utf16(&words[a..b]).unwrap(), "\"when\"");
        }
    }
    #[test]
    fn narrow_scalar_fast_path_rejects_partially_supported_bodies() {
        for body in [
            "INSERT INTO s.events(actor) VALUES (s.unknown())",
            "INSERT INTO events(actor) VALUES ($1)",
            "INSERT INTO s.events(actor) SELECT actor FROM s.events",
            "SELECT 1; SELECT 2",
            "SELECT $2",
        ] {
            let cap = fixture("sql", body);
            let catalog = Catalog::new(&cap.snapshot).unwrap();
            assert!(
                simple(
                    &cap.metadata[0].1,
                    &catalog,
                    &mut Changes::default(),
                    &mut HashSet::new()
                )
                .is_none(),
                "{body}"
            );
        }
    }

    #[test]
    fn sql_update_and_delete_use_the_same_table_and_parameter_bindings() {
        let body = "UPDATE s.events e SET actor = $1 WHERE e.actor = previous; DELETE FROM s.events e WHERE e.actor = $1;";
        let mut cap = fixture("sql", body);
        cap.metadata[0].1["argNames"] = json!(["previous"]);
        let (edges, proofs) = analyze(&cap).unwrap();
        assert_eq!(
            edges
                .iter()
                .map(|e| e["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["updates|f2|c2", "reads|f2|c2", "deletes|f2|r1"]
        );
        assert_eq!(proofs.len(), 3);
    }
    #[test]
    fn scalar_and_dependency_free_standard_functions() {
        for body in ["SELECT $1", "SELECT true;", "SELECT 124", "SELECT 'a''b'"] {
            assert_eq!(analyze(&fixture("sql", body)), Some((vec![], vec![])));
        }
        let mut cap = fixture("sql", "");
        cap.metadata[0].1["hasSQLBody"] = json!(true);
        assert_eq!(analyze(&cap), Some((vec![], vec![])));
        cap.snapshot["relationships"] = json!([{"id":"calls|f2|f3","source":"f2","target":"f3","kind":"calls","provenance":"catalog"}]);
        assert!(analyze(&cap).is_none());
    }

    #[test]
    fn rejected_bodies_use_lexical_fallback_only_after_parse_failure() {
        for language in ["sql", "plpgsql"] {
            let cap = fixture(language, "SELECT actor FROM s.events ! broken");
            let changes = super::analyze(&query::Catalog::new(&cap), &mut Parser::new()).unwrap();
            assert_eq!(changes.fallbacks, 1);
            assert_eq!(
                changes.edges,
                [
                    json!({"id":"reads|f2|r1","kind":"reads","source":"f2","target":"r1","provenance":"fallback"})
                ]
            );
        }
    }

    #[test]
    fn invalid_dynamic_command_retains_a_diagnostic_with_its_source_expression() {
        let body = "BEGIN EXECUTE 'SELECT ! broken !'; END";
        let cap = fixture("plpgsql", body);
        let changes = super::analyze(&query::Catalog::new(&cap), &mut Parser::new()).unwrap();
        assert_eq!(changes.fallbacks, 0);
        assert_eq!(
            changes.diagnostics,
            [
                json!({"ownerId":"f2","identifier":"EXECUTE","reason":"missing","snippet":"'SELECT ! broken !'"})
            ]
        );
    }

    #[test]
    fn repeated_performs_share_the_body_scan_and_keep_distinct_source_positions() {
        let tail = "actor FROM s.events";
        let body = format!(
            "BEGIN\n/* 😀 */ PERFORM {tail}; PERFORM {tail};\nPERFORM\n {tail} /* end */; END"
        );
        let cap = fixture("plpgsql", &body);
        let mut parser = Parser::new();
        let changes = super::analyze(&query::Catalog::new(&cap), &mut parser).unwrap();
        let def = cap.metadata[0].1["definition"].as_str().unwrap();
        let starts: Vec<_> = changes
            .proofs
            .iter()
            .map(|p| p["start"].as_u64().unwrap() as usize)
            .collect();
        assert_eq!(
            starts,
            def.match_indices(tail)
                .map(|(i, _)| def[..i].encode_utf16().count())
                .collect::<Vec<_>>()
        );
        assert_eq!(parser.scans, 1);
    }

    #[test]
    fn sql_routines_index_only_edges_from_intervening_analysis() {
        let mut capture = fixture("sql", "SELECT actor FROM s.events");
        let mut intervening = capture.metadata[0].clone();
        intervening.1["id"] = "f3".into();
        intervening.1["language"] = "plpgsql".into();
        intervening.1["body"] = "BEGIN PERFORM actor FROM s.events; END".into();
        intervening.1["definition"] =
            "CREATE PROCEDURE s.log_event(bigint) LANGUAGE plpgsql AS $$ BEGIN PERFORM actor FROM s.events; END $$".into();
        let mut last = capture.metadata[0].clone();
        last.1["id"] = "f4".into();
        capture.metadata.extend([intervening, last.clone(), last]);
        let catalog = query::Catalog::new(&capture);
        let changes = super::analyze(&catalog, &mut Parser::new()).unwrap();
        assert_eq!(
            changes.edges.iter().map(|e| &e["id"]).collect::<Vec<_>>(),
            ["reads|f2|c2", "reads|f3|c2", "reads|f4|c2"]
        );
        assert_eq!(changes.proofs.len(), 4);
        assert_eq!(catalog.prior_edges_scanned.get(), 1);
    }

    #[test]
    fn recursive_probe_preserves_edges_for_the_final_traversal() {
        let body = r#"WITH RECURSIVE seq(n) AS (
            SELECT e."when" FROM s.events e
            UNION ALL
            SELECT e.actor FROM s.events e, seq WHERE e."when" = seq.n
        ) SELECT n FROM seq"#;
        let cap = fixture("sql", body);
        let (edges, proofs) = analyze(&cap).unwrap();
        let targets: Vec<_> = edges.iter().map(|edge| &edge["target"]).collect();
        assert_eq!(targets, ["c1", "c2"]);
        let definition = cap.metadata[0].1["definition"].as_str().unwrap();
        let start = definition.find("e.actor").unwrap() as u64;
        assert_eq!(
            proofs
                .iter()
                .filter(|p| p["start"] == start && p["relationshipId"] == "reads|f2|c2")
                .count(),
            1
        );
    }

    #[test]
    fn pl_batch_keeps_catalog_and_intervening_edges_when_recording_proofs() {
        let capture = fixture("plpgsql", "BEGIN PERFORM e.actor FROM s.events AS e; END");
        let catalog = query::Catalog::new(&capture);
        let mut parser = Parser::new();
        let mut batch = pl::Batch::default();
        let mut changes = Changes::default();
        let known = HashSet::from(["reads|f2|c2".to_owned()]);
        let mut routine = capture.metadata[0].1.clone();
        pl::analyze(
            &catalog,
            &mut parser,
            &routine,
            &mut changes,
            &mut batch,
            &known,
        )
        .unwrap();
        assert!(changes.edges.is_empty());

        let prior = json!({"id":"reads|f3|c2","provenance":"fallback"});
        changes.edges.push(prior.clone());
        routine["id"] = "f3".into();
        pl::analyze(
            &catalog,
            &mut parser,
            &routine,
            &mut changes,
            &mut batch,
            &known,
        )
        .unwrap();
        assert_eq!(changes.edges, [prior]);
        assert_eq!(changes.proofs.len(), 2);
        assert_eq!(changes.proofs[0]["relationshipId"], "reads|f2|c2");
        assert_eq!(changes.proofs[1]["relationshipId"], "reads|f3|c2");
    }

    #[test]
    fn pl_calls_use_the_shared_overload_diagnostics() {
        let body = "BEGIN PERFORM pick('x'); END";
        let mut cap = fixture("plpgsql", body);
        for (id, oid) in [("f3", "25"), ("f4", "1043")] {
            cap.metadata.push(("routine".into(),json!({"id":id,"kind":"f","schema":"s","name":"pick","inputCount":1,"inputTypes":oid,"argTypes":[oid]})));
        }
        let changes = super::analyze(&query::Catalog::new(&cap), &mut Parser::new()).unwrap();
        assert_eq!(
            changes.diagnostics,
            [
                json!({"ownerId":"f2","identifier":"pick","reason":"ambiguous","snippet":"pick(...)","candidateIds":["f3","f4"]})
            ]
        );
    }
}
