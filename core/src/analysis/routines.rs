use super::{AnalysisResult, evidence::EvidenceSource, oid, parser::Parser, query};
#[cfg(test)]
use crate::catalog::Capture;
use query::InsertColumns;
use regex::{Match, Regex};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::LazyLock;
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

// The last alternative keeps unsupported punctuation visible so the
// shortcut rejects the whole statement instead of skipping over it.
static SIMPLE_TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(?:[^"]|"")*"|'(?:[^'\\]|'')*'|[A-Za-z_][A-Za-z_0-9$]*|\$?[0-9]+|[^ \t\n]"#)
        .unwrap()
});

fn keyword(t: &Match, k: &str) -> bool {
    t.as_str().eq_ignore_ascii_case(k)
}

fn identifier(t: &Match) -> Option<String> {
    let raw = t.as_str();
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let name = inner.replace("\"\"", "\"");
        return (!name.is_empty() && name.len() <= 63).then_some(name);
    }
    if raw.len() > 63 || !matches!(raw.as_bytes()[0], b'A'..=b'Z' | b'a'..=b'z' | b'_') {
        return None;
    }
    let upper = raw.to_ascii_uppercase();
    // PostgreSQL uses names such as SELECT and END_P for keyword tokens.
    if pg_query::protobuf::Token::from_str_name(&upper).is_some()
        || pg_query::protobuf::Token::from_str_name(&format!("{upper}_P")).is_some()
    {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

fn scalar(t: &Match, input_count: u64) -> bool {
    let s = t.as_str();
    if let Some(slot) = s.strip_prefix('$') {
        return slot
            .parse::<u32>()
            .is_ok_and(|n| n > 0 && u64::from(n) <= input_count);
    }
    (s.len() >= 2 && s.starts_with('\'') && s.ends_with('\''))
        || (s.len() < 100 && s.bytes().all(|c| c.is_ascii_digit()))
        || ["true", "false", "null", "current_timestamp", "current_date"]
            .iter()
            .any(|k| keyword(t, k))
}

fn scalar_type(oid: &Value) -> bool {
    // Plain built-in types recognized by the isolated PL compiler.
    matches!(
        oid.as_str(),
        Some(
            oid::BOOL
                | oid::INT8
                | oid::INT2
                | oid::INT4
                | oid::TEXT
                | oid::FLOAT4
                | oid::FLOAT8
                | oid::VARCHAR
                | oid::DATE
                | oid::TIMESTAMP
                | oid::TIMESTAMPTZ
                | oid::NUMERIC
                | oid::VOID
        )
    )
}

struct InsertTarget<'a> {
    id: &'a str,
    range: Range<usize>,
}

// Accept exactly one VALUES row of scalar constants and positional slots.
fn insert<'a>(
    stmt: &[Match],
    columns: &InsertColumns<'a>,
    slots: u64,
) -> Option<Vec<InsertTarget<'a>>> {
    let [into, schema, dot, table, open, rest @ ..] = stmt else {
        return None;
    };
    if !keyword(into, "into") || dot.as_str() != "." || open.as_str() != "(" {
        return None;
    }
    let schema = identifier(schema)?;
    let table = identifier(table)?;
    let mut toks = rest.iter();
    let mut targets = Vec::new();
    loop {
        let token = toks.next()?;
        let id = *columns.get(&(schema.as_str(), table.as_str(), identifier(token)?.as_str()))?;
        targets.push(InsertTarget {
            id,
            range: token.range(),
        });
        match toks.next()?.as_str() {
            "," => (),
            ")" => break,
            _ => return None,
        }
    }
    if !keyword(toks.next()?, "values") || toks.next()?.as_str() != "(" {
        return None;
    }
    for i in 0..targets.len() {
        if i > 0 && toks.next()?.as_str() != "," {
            return None;
        }
        if !scalar(toks.next()?, slots) {
            return None;
        }
    }
    (toks.next()?.as_str() == ")" && toks.next().is_none()).then_some(targets)
}

fn statement<'a>(tokens: &'a [Match<'a>], pl: bool) -> Option<&'a [Match<'a>]> {
    let tokens = if tokens.last()?.as_str() == ";" {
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
    (keyword(begin, "begin") && keyword(end, "end") && semi.as_str() == ";").then_some(rest)
}

#[cfg(test)]
pub(super) fn analyze(catalog: &query::Catalog, parser: &mut Parser) -> Option<AnalysisResult> {
    let mut result = AnalysisResult::default();
    analyze_into(catalog, parser, &mut result)?;
    Some(result)
}

pub(super) fn analyze_into(
    catalog: &query::Catalog,
    parser: &mut Parser,
    result: &mut AnalysisResult,
) -> Option<()> {
    let capture = catalog.capture;
    let mut routines: Vec<_> = capture
        .metadata
        .iter()
        .filter(|(k, r)| {
            k == "routine" && matches!(r["language"].as_str(), Some("sql" | "plpgsql"))
        })
        .map(|(_, r)| r)
        .collect();
    routines.sort_by_key(|r| r["id"].as_str());
    super::batch(&routines, parser, result, |rows, p, out| {
        analyze_routines(catalog, p, rows, out)
    })
}

fn analyze_routines(
    catalog: &query::Catalog,
    parser: &mut Parser,
    routines: &[&Value],
    result: &mut AnalysisResult,
) -> Option<()> {
    for &r in routines {
        if r["hasSQLBody"] == true {
            if catalog.has_standard_dependencies(r["id"].as_str()?)
                || r["argRelations"].as_array()?.iter().any(|v| v != "")
            {
                query::standard(catalog, parser, r, result)?;
            }
        } else if simple(r, catalog, result).is_some() {
            continue;
        } else if r["language"] == "plpgsql" {
            pl::analyze(catalog, parser, r, result)?;
        } else if query::routine(catalog, parser, r, result).is_none() {
            if !parser.sql_rejected(r["body"].as_str()?)? {
                return None;
            }
            fallback::analyze(catalog, r, result)?;
        }
    }
    Some(())
}

fn simple(r: &Value, catalog: &query::Catalog, result: &mut AnalysisResult) -> Option<()> {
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
    // The simple PL grammar requires BEGIN as its first token.
    if pl && !body.trim_start().get(..5)?.eq_ignore_ascii_case("begin") {
        return None;
    }
    let toks: Vec<_> = SIMPLE_TOKENS.find_iter(body).collect();
    let stmt = statement(&toks, pl)?;
    if let [op, value] = stmt
        && keyword(op, if pl { "return" } else { "select" })
        && scalar(value, slots)
    {
        if pl && (r["kind"] != "f" || r["returnType"] == oid::VOID) {
            return None;
        }
        return Some(());
    }
    let (op, rest) = stmt.split_first()?;
    if !keyword(op, "insert") {
        return None;
    }
    let targets = insert(rest, catalog.insert_columns()?, slots)?;
    let def = r["definition"].as_str()?;
    let stmt_start = op.start();
    let stmt_end = stmt.last()?.end();
    let source = if pl {
        &body[stmt_start..stmt_end]
    } else {
        body
    };
    let delta = if pl { stmt_start } else { 0 };
    let evidence = EvidenceSource::new(source, def);
    for target in targets {
        let id = result.edge(catalog, owner, "inserts", target.id, "parsed");
        let bytes = target.range.start - delta..target.range.end - delta;
        let snippet = evidence.snippet(bytes.start);
        result.push_proof(owner, id, snippet.to_owned(), evidence.utf16_range(bytes));
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analyze(capture: &Capture) -> Option<(Vec<Value>, Vec<Value>)> {
        let result = super::analyze(&query::Catalog::new(capture), &mut Parser::for_test())?;
        Some((result.edges, result.proofs))
    }

    #[test]
    fn trigger_values_read_the_event_table_before_the_insert_targets() {
        let body =
            "\nBEGIN\n INSERT INTO s.events(actor) VALUES (NEW.\"key\");\n RETURN NEW;\nEND;\n";
        let definition =
            format!("CREATE FUNCTION s.capture() RETURNS trigger LANGUAGE plpgsql AS $$ {body} $$");
        let capture = Capture {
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
    fn simple_insert_keeps_evidence_for_an_existing_catalog_edge() {
        let mut capture = fixture("sql", "INSERT INTO s.events(actor) VALUES ($1)");
        capture.snapshot["relationships"] = json!([{
            "id":"inserts|f2|c2", "source":"f2", "target":"c2", "kind":"inserts", "provenance":"catalog"
        }]);
        let mut result = AnalysisResult::default();
        simple(
            &capture.metadata[0].1,
            &query::Catalog::new(&capture),
            &mut result,
        )
        .unwrap();
        assert!(result.edges.is_empty());
        assert_eq!(result.proofs[0]["relationshipId"], "inserts|f2|c2");
    }

    #[test]
    fn parallel_routines_keep_proofs_in_catalog_order() {
        let mut capture = fixture("sql", "SELECT actor FROM s.events");
        let routine = capture.metadata.pop().unwrap();
        for i in (0..64).rev() {
            let mut row = routine.clone();
            row.1["id"] = format!("f{i:02}").into();
            capture.metadata.push(row);
        }
        let mut parser = Parser::for_test();
        let result = super::analyze(&query::Catalog::new(&capture), &mut parser).unwrap();
        assert_eq!(parser.scans, 32);
        assert_eq!(result.proofs.len(), 64);
        for (i, proof) in result.proofs.iter().enumerate() {
            assert_eq!(proof["id"], format!("e{i}"));
            assert_eq!(proof["ownerId"], format!("f{i:02}"));
            assert_eq!(proof["relationshipId"], result.edges[i]["id"]);
        }
    }

    #[test]
    fn shadowed_declarations_preserve_lines_and_block_bindings() {
        let body = "DECLARE\n a bigint; b text;\nBEGIN\n DECLARE a text;\n BEGIN PERFORM actor FROM s.events; END;\n INSERT INTO s.events(actor) VALUES (a);\nEND";
        let mut parser = Parser::for_test();
        let cap = fixture("plpgsql", body);
        let result = super::analyze(&query::Catalog::new(&cap), &mut parser).unwrap();
        assert_eq!(result.fallbacks, 0);
        assert_eq!(result.edges.len(), 2);
        assert_eq!(result.edges[0]["id"], "reads|f2|c2");
        assert_eq!(result.edges[1]["id"], "inserts|f2|c2");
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
        let (_, proofs) = analyze(&cap).unwrap();
        assert_eq!(proofs.len(), 3);
        assert_eq!(proofs[0]["snippet"], "INSERT INTO s.events( \"when\",");
        assert_eq!(
            proofs[1]["snippet"],
            "\"名𐐀\", actor) VALUES (CURRENT_TIMESTAMP, $1, $1)"
        );
        assert_eq!(proofs[1]["snippet"], proofs[2]["snippet"]);
        for (proof, expected) in proofs.iter().zip(["\"when\"", "\"名𐐀\"", "actor"]) {
            let start = proof["start"].as_u64().unwrap() as usize;
            let end = proof["end"].as_u64().unwrap() as usize;
            assert_eq!(String::from_utf16(&units[start..end]).unwrap(), expected);
        }
        cap.metadata[0].1["definition"] = format!("{def} {def}").into();
        for proof in analyze(&cap).unwrap().1 {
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
            "SELECT 1 + 2",
            "SELECT 'unclosed",
            "INSERT INTO s.events(actor) VALUES (/* comment */ $1)",
            "INSERT INTO s.events(actor) VALUES ($1::bigint)",
        ] {
            let cap = fixture("sql", body);
            let catalog = query::Catalog::new(&cap);
            assert!(
                simple(&cap.metadata[0].1, &catalog, &mut AnalysisResult::default()).is_none(),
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
            let result =
                super::analyze(&query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
            assert_eq!(result.fallbacks, 1);
            assert_eq!(
                result.edges,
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
        let result = super::analyze(&query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
        assert_eq!(result.fallbacks, 0);
        assert_eq!(
            result.diagnostics,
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
        let mut parser = Parser::for_test();
        let result = super::analyze(&query::Catalog::new(&cap), &mut parser).unwrap();
        let def = cap.metadata[0].1["definition"].as_str().unwrap();
        let starts: Vec<_> = result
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
    fn sql_and_pl_routines_share_edges_without_rescanning() {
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
        let result = super::analyze(&catalog, &mut Parser::for_test()).unwrap();
        assert_eq!(
            result.edges.iter().map(|e| &e["id"]).collect::<Vec<_>>(),
            ["reads|f2|c2", "reads|f3|c2", "reads|f4|c2"]
        );
        assert_eq!(result.proofs.len(), 4);
    }

    #[test]
    fn conflict_constraint_reads_only_the_target_tables_key() {
        let mut cap = fixture(
            "sql",
            "INSERT INTO s.events(actor) VALUES ($1) ON CONFLICT ON CONSTRAINT event_key DO NOTHING",
        );
        cap.snapshot["objects"].as_array_mut().unwrap().extend([
            json!({"id":"r2","schema":"other","name":"archive","kind":"table"}),
            json!({"id":"k2","kind":"constraint","parentId":"r2","name":"event_key","detail":"UNIQUE (actor)"}),
            json!({"id":"k1","kind":"constraint","parentId":"r1","name":"event_key","detail":"UNIQUE (actor)"}),
        ]);
        cap.snapshot["columns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"c3","objectId":"r2","name":"actor"}));
        cap.snapshot["relationships"] = json!([
            {"id":"other","kind":"constrains","source":"k2","target":"c3"},
            {"id":"key","kind":"constrains","source":"k1","target":"c2"}
        ]);
        let (edges, _) = analyze(&cap).unwrap();
        let reads: Vec<_> = edges
            .iter()
            .filter(|e| e["kind"] == "reads")
            .map(|e| &e["target"])
            .collect();
        assert_eq!(reads, ["c2"]);
    }

    #[test]
    fn nested_cte_shadowing_preserves_the_outer_columns() {
        for (outer, inner) in [("", ""), ("RECURSIVE", ""), ("", "RECURSIVE")] {
            let body = format!(
                r#"WITH {outer} q AS (SELECT actor FROM s.events)
                SELECT q.actor, (WITH {inner} q AS (SELECT "when" FROM s.events)
                                 SELECT "when" FROM q), q.actor FROM q"#
            );
            let cap = fixture("sql", &body);
            let (edges, proofs) = analyze(&cap).unwrap();
            assert_eq!(edges.len(), 2);
            let targets: Vec<_> = proofs.iter().map(|p| &p["relationshipId"]).collect();
            assert_eq!(
                targets,
                [
                    "reads|f2|c2",
                    "reads|f2|c2",
                    "reads|f2|c1",
                    "reads|f2|c1",
                    "reads|f2|c2"
                ]
            );
        }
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
        let mut capture = fixture("plpgsql", "BEGIN PERFORM e.actor FROM s.events AS e; END");
        capture.snapshot["relationships"] = json!([{
            "id":"reads|f2|c2", "source":"f2", "target":"c2", "kind":"reads", "provenance":"catalog"
        }]);
        let catalog = query::Catalog::new(&capture);
        let mut parser = Parser::for_test();
        let mut result = AnalysisResult::default();
        let mut routine = capture.metadata[0].1.clone();
        pl::analyze(&catalog, &mut parser, &routine, &mut result).unwrap();
        assert!(result.edges.is_empty());

        routine["id"] = "f3".into();
        let sql =
            json!({"id":"f3","body":"SELECT actor FROM s.events","schema":"s","language":"sql"});
        query::routine(&catalog, &mut parser, &sql, &mut result).unwrap();
        assert_eq!(result.edges.len(), 1);
        assert_eq!(result.edges[0]["id"], "reads|f3|c2");
        pl::analyze(&catalog, &mut parser, &routine, &mut result).unwrap();
        assert_eq!(result.edges.len(), 1);
        assert_eq!(result.proofs.len(), 3);
        assert_eq!(result.proofs[0]["relationshipId"], "reads|f2|c2");
        assert_eq!(result.proofs[1]["relationshipId"], "reads|f3|c2");
        assert_eq!(result.proofs[2]["relationshipId"], "reads|f3|c2");
    }

    #[test]
    fn repeated_quoted_calls_share_the_body_scan_and_keep_distinct_ranges() {
        let name = r#"s."log""🗺""#;
        let body = format!("BEGIN /* 🎯 */ CALL {name}(); CALL {name}(); END");
        let mut cap = fixture("plpgsql", &body);
        cap.metadata.push((
            "routine".into(),
            json!({
                "id":"p","kind":"p","schema":"s","name":"log\"🗺","inputCount":0,
                "argTypes":[],"inputTypes":""
            }),
        ));
        let mut parser = Parser::for_test();
        let result = super::analyze(&query::Catalog::new(&cap), &mut parser).unwrap();
        assert_eq!(parser.scans, 1);
        assert_eq!(result.edges.len(), 1);
        assert_eq!(result.proofs.len(), 2);
        let def = cap.metadata[0].1["definition"].as_str().unwrap();
        for (i, (offset, _)) in def.match_indices(name).enumerate() {
            let proof = &result.proofs[i];
            assert_eq!(proof["id"], format!("e{i}"));
            assert_eq!(proof["relationshipId"], "calls|f2|p");
            assert_eq!(proof["snippet"], format!("{name}()"));
            let start = def[..offset].encode_utf16().count();
            assert_eq!(proof["start"], start);
            assert_eq!(proof["end"], start + name.encode_utf16().count());
        }
    }

    #[test]
    fn pl_calls_use_the_shared_overload_diagnostics() {
        let body = "BEGIN PERFORM pick('x'); END";
        let mut cap = fixture("plpgsql", body);
        for (id, oid) in [("f3", "25"), ("f4", "1043")] {
            cap.metadata.push(("routine".into(),json!({"id":id,"kind":"f","schema":"s","name":"pick","inputCount":1,"inputTypes":oid,"argTypes":[oid]})));
        }
        let result = super::analyze(&query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
        assert_eq!(
            result.diagnostics,
            [
                json!({"ownerId":"f2","identifier":"pick","reason":"ambiguous","snippet":"pick(...)","candidateIds":["f3","f4"]})
            ]
        );
    }
}
