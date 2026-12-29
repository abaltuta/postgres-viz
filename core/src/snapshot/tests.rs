use super::query::find;
use super::*;
use serde_json::{Value, json};

const QUOTED_INVOICES: &[u8] = include_bytes!("../../../test/fixtures/quoted-invoices.pgviz.json");

fn read_query(bytes: &[u8]) -> Result<Query<'_>, String> {
    super::read_query(bytes, std::path::Path::new(""))
}

#[test]
fn repeated_reviews_share_only_the_snapshot() {
    let query = read_query(QUOTED_INVOICES).unwrap();
    let reviewer = query.reviewer();
    let sql = r#"ALTER TABLE billing."Invoices" ALTER COLUMN amount TYPE integer"#;
    let expected = query.review(sql).unwrap();
    assert_eq!(
        expected["changes"][0]["affected"].as_array().unwrap().len(),
        2
    );
    assert!(reviewer.index.get().is_none());
    assert_eq!(reviewer.review(sql).unwrap(), expected);
    assert!(reviewer.index.get().is_some());
    assert!(reviewer.review("ALTER TABLE").is_err());
    let other = "DROP VIEW billing.summary";
    assert_eq!(
        reviewer.review(other).unwrap(),
        query.review(other).unwrap()
    );
    assert_eq!(reviewer.review(sql).unwrap(), expected);
}

#[test]
fn review_skips_ambiguous_columns_and_keeps_other_actions() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["columns"][1]["name"] = json!("amount");
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes)
        .unwrap()
        .review(r#"ALTER TABLE billing."Invoices" DROP COLUMN amount, DROP COLUMN previous_id;"#)
        .unwrap();
    assert_eq!(report["partial"], true);
    assert_eq!(report["changes"].as_array().unwrap().len(), 1);
    assert_eq!(report["changes"][0]["target"]["id"], "previous");
    assert_eq!(report["issues"][0]["action"], 1);
    assert_eq!(
        report["issues"][0]["message"],
        r#"Ambiguous column: billing."Invoices".amount"#
    );
}

#[test]
fn review_keeps_parentheses_in_relation_names() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"][0]["name"] = json!("invoice_total()");
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes)
        .unwrap()
        .review(r#"DROP TABLE billing."invoice_total()"; DROP TABLE billing.invoice_total;"#)
        .unwrap();
    assert_eq!(report["changes"][0]["target"]["id"], "t");
    assert_eq!(
        report["issues"][0]["message"],
        "No matching table: billing.invoice_total"
    );
}

#[test]
fn review_matches_overloads_by_input_types_for_each_action() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"][1]["name"] = json!("invoice_total(INOUT x numeric(9,2), OUT label text)");
    snapshot["objects"].as_array_mut().unwrap().extend([
        json!({"id":"other","kind":"function","schema":"billing","name":"invoice_total(x text)"}),
        json!({"id":"custom","kind":"function","schema":"billing","name":"invoice_total(x billing.currency)"}),
        json!({"id":"bad","kind":"function","schema":"billing","name":"unrelated(x @)"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes).unwrap().review(
        "CREATE OR REPLACE FUNCTION billing.invoice_total(text) RETURNS int LANGUAGE sql RETURN 1;
         CREATE OR REPLACE FUNCTION billing.invoice_total(numeric) RETURNS int LANGUAGE sql RETURN 2;
         CREATE OR REPLACE FUNCTION billing.invoice_total(text) RETURNS int LANGUAGE sql RETURN 3;"
    ).unwrap();
    assert_eq!(report["issues"], json!([]));
    let changes = report["changes"].as_array().unwrap();
    let ids: Vec<_> = changes.iter().map(|c| &c["target"]["id"]).collect();
    assert_eq!(ids, ["other", "f", "other"]);
    assert_eq!(changes[1]["affected"][0]["id"], "v");
}

#[test]
fn review_distinguishes_missing_and_duplicate_overloads() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"][1]["name"] = json!("invoice_total(x int)");
    snapshot["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"other","kind":"function","schema":"billing","name":"invoice_total(y integer)"}));
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes)
        .unwrap()
        .review("CREATE OR REPLACE FUNCTION billing.invoice_total(int) RETURNS int LANGUAGE sql RETURN 1;
                 CREATE OR REPLACE FUNCTION billing.invoice_total() RETURNS int LANGUAGE sql RETURN 1;")
        .unwrap();
    assert_eq!(report["changes"], json!([]));
    assert_eq!(
        report["issues"][0]["message"],
        "Ambiguous function: billing.invoice_total(integer)"
    );
    assert_eq!(
        report["issues"][1]["message"],
        "No matching function: billing.invoice_total()"
    );
}

#[test]
fn review_prefers_a_blocking_default_on_the_same_column() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["relationships"].as_array_mut().unwrap().extend([
        json!({"id":"first","source":"b","target":"a","kind":"reads","provenance":"catalog"}),
        json!({"id":"second","source":"b","target":"a","kind":"default","provenance":"catalog"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes)
        .unwrap()
        .review(r#"ALTER TABLE billing."Invoices" ALTER COLUMN amount TYPE integer"#)
        .unwrap();
    let first = &report["changes"][0]["affected"][0];
    assert_eq!(first["effect"], "potential_blocker");
    assert_eq!(first["relationship"]["id"], "second");
}

#[test]
fn review_prefers_confirmed_paths_at_the_same_depth() {
    let mut snapshot: Value = serde_json::from_slice(QUOTED_INVOICES).unwrap();
    snapshot["objects"] = json!([
        {"id":"t","kind":"table","name":"t","schema":"s"},
        {"id":"a","kind":"view","name":"a","schema":"s"},
        {"id":"b","kind":"view","name":"b","schema":"s"},
        {"id":"c","kind":"view","name":"c","schema":"s"},
        {"id":"d","kind":"view","name":"d","schema":"s"}
    ]);
    snapshot["columns"] =
        json!([{"id":"x","objectId":"t","name":"x","type":"integer","position":1}]);
    snapshot["definitions"] = json!([]);
    snapshot["evidence"] = json!([]);
    snapshot["diagnostics"] = json!({"warnings":[],"unresolved":[]});
    snapshot["relationships"] = json!([
        {"id":"1","source":"a","target":"x","kind":"reads","provenance":"fallback"},
        {"id":"2","source":"a","target":"x","kind":"reads","provenance":"parsed"},
        {"id":"3","source":"a","target":"x","kind":"reads","provenance":"catalog"},
        {"id":"4","source":"b","target":"x","kind":"reads","provenance":"parsed"},
        {"id":"5","source":"c","target":"a","kind":"reads","provenance":"fallback"},
        {"id":"6","source":"c","target":"b","kind":"reads","provenance":"parsed"},
        {"id":"7","source":"d","target":"c","kind":"reads","provenance":"parsed"},
        {"id":"8","source":"d","target":"x","kind":"reads","provenance":"fallback"}
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let report = read_query(&bytes)
        .unwrap()
        .review("ALTER TABLE s.t ALTER COLUMN x TYPE bigint")
        .unwrap();
    let rows = &report["changes"][0]["affected"];
    assert_eq!(rows[0]["effect"], "potential_blocker");
    assert_eq!(rows[0]["relationship"]["id"], "3");
    assert_eq!(rows[2]["id"], "d");
    assert_eq!(rows[2]["depth"], 1);
    assert_eq!(rows[3]["viaId"], "b");
    assert_eq!(rows[3]["possible"], false);
}

fn refs(
    s: &Value,
    selector: &str,
    column: bool,
    direction: &str,
    depth: usize,
    json: bool,
) -> Result<String, String> {
    read_query(&serde_json::to_vec(s).unwrap())?.refs(selector, column, direction, depth, json)
}

#[test]
fn ambiguous_column_labels_round_trip_by_id_only() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"][3]["name"] = json!("amount");
    let selector = r#"billing."Invoices".amount"#;
    assert_eq!(
        find(&snapshot, "amount").unwrap(),
        format!("column\t{selector}\nconstraint\t{selector}\n")
    );
    snapshot["columns"][1]["name"] = json!("amount");
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    assert_eq!(
        query.refs(selector, true, "incoming", 1, true).unwrap_err(),
        r#"ambiguous column label "billing.\"Invoices\".amount""#
    );
    let found = query.find("amount").unwrap();
    assert_eq!(
        found,
        format!("column\t@id:\"a\"\ncolumn\t@id:\"b\"\nconstraint\t{selector}\n")
    );
    for (line, id) in found.lines().zip(["a", "b"]) {
        let selector = line.split_once('\t').unwrap().1;
        let report = query
            .impact(selector, true, "incoming", None, true, Default::default())
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&report).unwrap()["column"]["id"],
            id
        );
    }
}

#[test]
fn control_characters_stay_escaped_in_find_and_refs_text() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    for name in ["total\u{7}", "total\npaid"] {
        snapshot["columns"][0]["name"] = json!(name);
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        let query = read_query(&bytes).unwrap();
        let found = query.find(name).unwrap();
        let escaped = serde_json::to_string(&format!(r#"billing."Invoices"."{name}""#)).unwrap();
        assert_eq!(found, format!("column\t@{escaped}\n"));
        let selector = found.trim_end().split_once('\t').unwrap().1;
        let report = query.refs(selector, true, "incoming", 1, false).unwrap();
        assert_eq!(report.lines().next(), Some(escaped.as_str()));
        assert!(report.lines().nth(1).unwrap().contains(&escaped));
    }
}

#[test]
fn column_lookup_prefers_exact_names_before_clipping_at_utf8_boundaries() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    let prefix = "a".repeat(62);
    snapshot["columns"][0]["name"] = json!(format!("{prefix}é"));
    snapshot["columns"][1]["name"] = json!(prefix);
    for (suffix, expected) in [("é", "a"), ("界", "b")] {
        let selector = format!(r#"billing."Invoices".{prefix}{suffix}"#);
        let output = refs(&snapshot, &selector, true, "incoming", 1, true).unwrap();
        let report: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(report["column"]["id"], expected);
    }
}

#[test]
fn column_lookup_clips_each_qualified_identifier() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    let name = "a".repeat(63);
    snapshot["objects"][0]["schema"] = json!(name);
    snapshot["objects"][0]["name"] = json!(name);
    snapshot["columns"][0]["name"] = json!(name);
    let selector = format!("{name}x.{name}y.{name}z");
    assert!(refs(&snapshot, &selector, true, "incoming", 1, true).is_ok());
}

#[test]
fn quoted_selectors_preserve_embedded_quotes_and_report_ambiguity() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"][0]["name"] = json!("A\"B");
    snapshot["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"other","schema":"billing","name":"A\"B","kind":"view"}));
    let select = |name, column| refs(&snapshot, name, column, "incoming", 1, true);
    assert!(select(r#"billing."A""B".amount"#, true).is_ok());
    for bad in [r#"billing."".amount"#, r#"billing."A.amount"#] {
        assert_eq!(
            select(bad, true).unwrap_err(),
            "--column expects a SQL-qualified schema.table.column"
        );
    }
    assert_eq!(
        select(r#"billing."A""B""#, false).unwrap_err(),
        r#"ambiguous object label "billing.\"A\"\"B\"" (table and view)"#
    );
}

#[test]
fn column_lookup_decodes_unicode_escape_literals() {
    let s = read(QUOTED_INVOICES).unwrap();
    let col = r#"billing."Invoices".U&"!006demo" UESCAPE E'!'"#;
    assert!(refs(&s, col, true, "incoming", 1, true).is_ok());
}

#[test]
fn all_readers_reject_invalid_json_extensions() {
    let base = std::str::from_utf8(QUOTED_INVOICES).unwrap();
    for extension in [
        r#""\ud800""#.to_owned(),
        r#""\udfff""#.to_owned(),
        "1e999".to_owned(),
        format!("{}0{}", "[".repeat(400), "]".repeat(400)),
    ] {
        let input = format!(r#"{{"extension":{extension},{}"#, &base[1..]);
        let bytes = input.as_bytes();
        let error = read(bytes).unwrap_err();
        assert!(error.starts_with("invalid snapshot JSON:"));
        assert_eq!(read_query(bytes).err().unwrap(), error);
        assert_eq!(redact(bytes).err().unwrap(), error);
        assert_eq!(
            diff(QUOTED_INVOICES, bytes, false, false, false).unwrap_err(),
            "invalid after snapshot"
        );
    }
}

#[test]
fn malformed_json_is_rejected_and_valid_unicode_extensions_are_ignored() {
    for bytes in [
        b"\xff".as_slice(),
        b"{}x",
        b"{",
        b"",
        br#"{"x":0.}"#,
        br#"{"x":[1,]}"#,
    ] {
        assert!(
            read(bytes)
                .unwrap_err()
                .starts_with("invalid snapshot JSON:")
        );
    }
    let base = std::str::from_utf8(QUOTED_INVOICES).unwrap();
    let escaped_key = base.replace(r#""id""#, r#""\u0069d""#);
    assert_eq!(
        read(escaped_key.as_bytes()).unwrap(),
        read(QUOTED_INVOICES).unwrap()
    );
    let input = base.replace(
        r#""commerce""#,
        r#""\ud83d\udca1東京","ignored":{"ok":[true,42]}"#,
    );
    let mut expected = read(QUOTED_INVOICES).unwrap();
    expected["database"] = json!("💡東京");
    assert_eq!(read(input.as_bytes()).unwrap(), expected);
}

#[test]
fn query_validation_matches_the_owned_reader() {
    let escaped = std::str::from_utf8(QUOTED_INVOICES)
        .unwrap()
        .replace("\"commerce\"", r#""a\ud800b""#);
    for bytes in [
        QUOTED_INVOICES,
        escaped.as_bytes(),
        b"{}x",
        b"[]",
        b"{}",
        b"\xff",
        br#"{"graph":{}}"#,
    ] {
        assert_eq!(read_query(bytes).map(|_| ()), read(bytes).map(|_| ()));
    }

    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    let edge = &mut snapshot["relationships"][0];
    *edge = Value::Array(
        Record::Relationship.fields()[..5]
            .iter()
            .map(|&field| edge[field].clone())
            .collect(),
    );
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    assert_eq!(
        read_query(&bytes).err().unwrap(),
        "invalid snapshot: relationships: item 0: expected an object"
    );
}

#[test]
fn nested_validation_preserves_field_order_and_error_paths() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["diagnostics"]["unresolved"] = json!([{
        "ownerId": "a", "identifier": "x", "reason": "unknown", "snippet": "",
        "candidateIds": ["a", 1]
    }]);
    snapshot["schemas"]["exclude"] = json!([1]);
    let check = |snapshot: &Value, message: &str| {
        assert_eq!(validate(snapshot).unwrap_err(), message);
        let bytes = serde_json::to_vec(snapshot).unwrap();
        assert_eq!(read_query(&bytes).err().unwrap(), message);
    };
    check(
        &snapshot,
        "invalid snapshot: schemas: exclude: item 0: expected a string",
    );
    snapshot["schemas"]["exclude"] = json!([]);
    check(
        &snapshot,
        "invalid snapshot: diagnostics: unresolved: item 0: candidateIds: item 1: expected a string",
    );
}

#[test]
fn safe_integer_fields_use_correctly_rounded_float64_values() {
    let s = std::str::from_utf8(QUOTED_INVOICES).unwrap();
    let close = s.replace("\"version\": 1", "\"version\": 1.00000000000000009");
    assert_eq!(read(close.as_bytes()).unwrap()["version"], 1);
    let fractional = s.replace("\"version\": 1", "\"version\": 15.000000000000001");
    assert_eq!(
        read(fractional.as_bytes()).unwrap_err(),
        "invalid snapshot: version: expected a safe integer"
    );
}

#[test]
fn column_positions_are_unique_per_owner_in_any_row_order() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["columns"] = json!([
        {"id":"a","objectId":"r1","name":"a","type":"int","position":1},
        {"id":"b","objectId":"r1","name":"b","type":"int","position":2},
        {"id":"c","objectId":"r1","name":"c","type":"int","position":3},
    ]);
    snapshot["objects"] = json!([
        {"id":"r1","schema":"s","name":"t","kind":"table"},
        {"id":"r2","schema":"s","name":"u","kind":"table"},
    ]);
    for collection in ["relationships", "definitions", "evidence"] {
        snapshot[collection] = json!([]);
    }
    snapshot["columns"][1]["position"] = json!(1);
    assert_eq!(validate(&snapshot), Err("invalid column \"b\"".into()));
    snapshot["columns"][1]["position"] = json!(3);
    snapshot["columns"][2]["position"] = json!(1);
    assert_eq!(validate(&snapshot), Err("invalid column \"c\"".into()));
    snapshot["columns"][2]["position"] = json!(2);
    assert_eq!(validate(&snapshot), Ok(()));
    snapshot["columns"][2]["objectId"] = json!("r2");
    snapshot["columns"][2]["position"] = json!(1);
    assert_eq!(validate(&snapshot), Ok(()));
}

#[test]
fn json_selectors_round_trip_through_find_refs_and_impact() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"].as_array_mut().unwrap().extend([
        json!({"id":"a\u{7}💡", "schema":"s","name":"duplicate","kind":"table"}),
        json!({"id":"z", "schema":"s","name":"duplicate","kind":"view"}),
        json!({"id":"odd", "schema":"s","name":"odd\n\u{b}💡","kind":"table"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    for (term, escaped, id) in [
        ("duplicate", r#"@id:"a\u0007\ud83d\udca1""#, "a\u{7}💡"),
        ("odd", r#"@"s.\"odd\n\u000b\ud83d\udca1\"""#, "odd"),
    ] {
        let found = query.find(term).unwrap();
        let selector = found.lines().next().unwrap().split_once('\t').unwrap().1;
        for input in [selector, escaped] {
            let refs = query.refs(input, false, "incoming", 1, true).unwrap();
            let impact = query
                .impact(input, false, "incoming", None, true, Default::default())
                .unwrap();
            for output in [refs, impact] {
                assert_eq!(
                    serde_json::from_str::<Value>(&output).unwrap()["object"]["id"],
                    id
                );
            }
        }
    }
}

#[test]
fn selectors_reject_non_json_literals() {
    let s = read(QUOTED_INVOICES).unwrap();
    for literal in [
        "'f'",
        "`f`",
        "bad",
        "null",
        r#""\xff""#,
        r#""\141""#,
        r#""\a""#,
        r#""\v""#,
        r#""\U00000066""#,
        r#""\ud800""#,
        r#""f"x"#,
    ] {
        assert_eq!(
            refs(&s, &format!("@{literal}"), false, "bad", 0, true).unwrap_err(),
            "invalid escaped selector"
        );
        assert_eq!(
            refs(&s, &format!("@id:{literal}"), false, "incoming", 1, true).unwrap_err(),
            "invalid object ID selector"
        );
    }
    assert_eq!(
        refs(&s, "@\"\"", false, "incoming", 1, true).unwrap_err(),
        "refs requires exactly one of --column or --object"
    );
    assert_eq!(
        refs(&s, "@id:\"\"", false, "incoming", 1, true).unwrap_err(),
        "invalid object ID selector"
    );
}

#[test]
fn find_uses_unicode_15_case_folding() {
    let mut renamed = read(QUOTED_INVOICES).unwrap();
    renamed["objects"][0]["name"] = json!("\u{a7cb}");
    assert_eq!(
        find(&renamed, "\u{0264}").unwrap(),
        "No matching objects or columns.\n"
    );
}

#[test]
fn mismatched_compact_record_keeps_named_fields_and_validation_order() {
    let value = json!({"id":"c1_1","objectId":"r1","name":"n","type":"int","position":1});
    let bytes = serde_json::to_vec(&json!({"columns":[value]})).unwrap();
    let snapshot = borrowed::decode(&bytes).unwrap();
    let compact = &snapshot["columns"].as_array().unwrap()[0];
    assert_eq!(
        check_row(compact, Record::Object),
        check_row(&value, Record::Object)
    );
    assert_eq!(
        check_row(compact, Record::Object),
        Err("missing schema".into())
    );
}

#[test]
fn snapshot_and_refs_use_json_strings_and_preserve_field_order() {
    let s = json!({"format":"postgres-viz","version":1,"capturedAt":"2025-01-01T00:00:00Z",
        "database":"</script>&\n\u{001c}\u{2028}\u{2029}é","schemas":{"include":null,"exclude":[]},
        "objects":[{"id":"a","kind":"table","name":"orders","schema":"s","detail":""}],
        "columns":[],"relationships":[],"definitions":[],"evidence":[],"diagnostics":{"unresolved":[],"warnings":[]}});
    let expected = concat!(
        r#"{"format":"postgres-viz","version":1,"capturedAt":"2025-01-01T00:00:00Z","database":"</script>&\n\u001c"#,
        "\u{2028}\u{2029}",
        r#"é","schemas":{"include":null,"exclude":[]},"objects":[{"id":"a","schema":"s","name":"orders","kind":"table"}],"columns":[],"relationships":[],"definitions":[],"evidence":[],"diagnostics":{"warnings":[],"unresolved":[]}}"#,
        "\n"
    );
    let mut buffer = Vec::new();
    crate::wire::write_snapshot(&mut buffer, &s).unwrap();
    assert_eq!(buffer, expected.as_bytes());
    assert_eq!(
        crate::wire::marshal_snapshot(&s),
        expected.trim_end().as_bytes()
    );
    assert_eq!(
        refs(&s, "s.orders", false, "incoming", 2, true).unwrap(),
        concat!(
            r#"{"database":"</script>&\n\u001c"#,
            "\u{2028}\u{2029}",
            r#"é","object":{"id":"a","schema":"s","name":"orders","kind":"table"},"paths":[]}"#,
            "\n"
        )
    );
}

#[test]
fn shared_reader_cases() {
    let cases: Vec<Value> = serde_json::from_slice(include_bytes!(
        "../../../test/fixtures/snapshot-reader-cases.json"
    ))
    .unwrap();
    for case in cases {
        let mut fixture: Value = serde_json::from_slice(QUOTED_INVOICES).unwrap();
        fixture["diagnostics"]["unresolved"] =
            json!([{"ownerId":"f","identifier":"x","reason":"unknown","snippet":"x"}]);
        let path: Vec<_> = case["path"].as_str().unwrap().split('.').collect();
        let (key, parents) = path.split_last().unwrap();
        let mut row = &mut fixture;
        for component in parents {
            row = if let Ok(index) = component.parse::<usize>() {
                &mut row[index]
            } else {
                &mut row[*component]
            };
        }
        let fields = row.as_object_mut().unwrap();
        if let Some(value) = case.get("value") {
            fields.insert(key.to_string(), value.clone());
        } else if let Some(value) = fields.remove(*key)
            && let Some(rename) = case["rename"].as_str()
        {
            fields.insert(rename.to_string(), value);
        }
        assert_eq!(
            read(&serde_json::to_vec(&fixture).unwrap()).is_ok(),
            case["valid"] == true,
            "{case}"
        );
    }
}

#[test]
fn find_and_traverse_commerce() {
    let s = read(QUOTED_INVOICES).unwrap();
    assert_eq!(
        find(&s, "MEMO").unwrap(),
        "column\tbilling.\"Invoices\".memo\n"
    );
    let report: Value = serde_json::from_str(
        &refs(&s, "billing.\"Invoices\".amount", true, "incoming", 2, true).unwrap(),
    )
    .unwrap();
    assert_eq!(report["column"], s["columns"][0]);
    assert_eq!(
        report["paths"][0][0]["sourceName"],
        "billing.invoice_total()"
    );
    assert_eq!(
        report["paths"][1][1]["evidence"][0]["definition"],
        s["definitions"][1]["sql"]
    );
    assert_eq!(report["paths"].as_array().unwrap().len(), 2);
    assert_eq!(
        refs(&s, "billing.\"Invoices\".memo", true, "outgoing", 1, false).unwrap(),
        "No recorded outgoing references.\n"
    );
}

#[test]
fn direction_errors_precede_depth_and_endpoint_errors() {
    let query = read_query(QUOTED_INVOICES).unwrap();
    let expected = "--direction must be incoming or outgoing";
    assert_eq!(
        query.refs("missing", false, "bad", 0, true).unwrap_err(),
        expected
    );
    assert_eq!(
        query
            .impact("missing", false, "bad", Some(0), true, Default::default())
            .unwrap_err(),
        expected
    );
}

#[test]
fn refs_matches_the_table_id_while_impact_includes_its_columns() {
    let query = read_query(QUOTED_INVOICES).unwrap();
    let table = r#"billing."Invoices""#;
    let paths = query.refs(table, false, "incoming", 1, true).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&paths).unwrap()["paths"],
        json!([])
    );
    let report = query
        .impact(table, false, "incoming", Some(1), true, Default::default())
        .unwrap();
    let report: Value = serde_json::from_str(&report).unwrap();
    let links: Vec<_> = rows(&report, "links")
        .iter()
        .map(|link| field(link, "id"))
        .collect();
    assert_eq!(links, ["reads", "fk"]);
}

#[test]
fn impact_walks_actual_endpoints_in_both_directions() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["diagnostics"]["unresolved"] = json!([{
        "ownerId":"f", "identifier":"x", "reason":"unknown", "snippet":"x",
        "candidateIds":["a","f"]
    }]);
    snapshot["columns"].as_array_mut().unwrap().extend([
        json!({"id":"total","objectId":"v","name":"total","type":"numeric","position":1}),
        json!({"id":"other","objectId":"v","name":"other","type":"numeric","position":2}),
    ]);
    snapshot["relationships"].as_array_mut().unwrap().extend([
        json!({"id":"constrains","source":"k","target":"key","kind":"constrains","provenance":"catalog"}),
        json!({"id":"selects","source":"total","target":"v","kind":"selects","provenance":"catalog"}),
        json!({"id":"parallel","source":"total","target":"f","kind":"selects","provenance":"catalog"}),
        json!({"id":"cycle","source":"a","target":"total","kind":"reads","provenance":"parsed"}),
        json!({"id":"sibling","source":"b","target":"other","kind":"reads","provenance":"parsed"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    let impact = |selector, column, direction, depth| {
        let report: Value = serde_json::from_str(
            &query
                .impact(selector, column, direction, depth, true, Default::default())
                .unwrap(),
        )
        .unwrap();
        let links: Vec<_> = rows(&report, "links")
            .iter()
            .map(|link| {
                (
                    field(link, "id").to_owned(),
                    link["distance"].as_u64().unwrap(),
                )
            })
            .collect();
        (report, links)
    };
    let (report, links) = impact(r#"billing."Invoices".amount"#, true, "incoming", None);
    assert_eq!(
        links,
        [
            ("reads", 1),
            ("calls", 2),
            ("parallel", 2),
            ("selects", 3),
            ("cycle", 3)
        ]
        .map(|(id, distance)| (id.to_owned(), distance))
    );
    assert_eq!(report["truncated"], false);
    assert_eq!(report["ownerName"], r#"billing."Invoices""#);
    let candidates = &report["diagnostics"]["unresolved"][0]["candidates"];
    assert_eq!(candidates[0]["inScope"], true);
    assert_eq!(candidates[1]["inScope"], false);
    assert_eq!(rows(&report, "scope").len(), 1);
    let (limited, links) = impact(r#"billing."Invoices".amount"#, true, "incoming", Some(2));
    assert_eq!(links.len(), 3);
    assert_eq!(limited["truncated"], true);
    let (exact, _) = impact("billing.summary.other", true, "incoming", Some(1));
    assert_eq!(exact["truncated"], false);

    let (object, links) = impact(r#"@id:"t""#, false, "outgoing", None);
    let ids: Vec<_> = rows(&object, "scope")
        .iter()
        .map(|row| field(row, "id"))
        .collect();
    assert_eq!(ids, ["t", "a", "b", "key", "previous", "k"]);
    assert!(links.contains(&("constrains".into(), 1)));
    let fk = rows(&object, "links")
        .iter()
        .find(|row| row["id"] == "fk")
        .unwrap();
    assert_eq!(fk["constraintId"], "k");
    assert_eq!(fk["position"], 1);
    assert_eq!(fk["sourceName"], r#"billing."Invoices".previous_id"#);
}

#[test]
fn impact_targets_one_shortest_recorded_path() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["relationships"].as_array_mut().unwrap().extend([
        json!({"id":"cycle","source":"a","target":"f","kind":"reads","provenance":"parsed"}),
        json!({"id":"branch","source":"b","target":"a","kind":"selects","provenance":"parsed"}),
        json!({"id":"branch_to_view","source":"v","target":"b","kind":"selects","provenance":"parsed"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    let column = r#"billing."Invoices".amount"#;
    let target = |selector, is_column| ImpactOptions {
        target: Some((selector, is_column)),
        ..Default::default()
    };
    let incoming = |destination, is_column, depth, json_output| {
        query
            .impact(
                column,
                true,
                "incoming",
                depth,
                json_output,
                target(destination, is_column),
            )
            .unwrap()
    };
    let output = incoming("billing.summary", false, Some(2), true);
    let report: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(
        report["destination"],
        json!({"id":"v","name":"billing.summary","kind":"view"})
    );
    assert_eq!(report["found"], true);
    assert_eq!(report["truncated"], false);
    let links = rows(&report, "links");
    assert_eq!(links.len(), 2);
    assert_eq!(links[0]["id"], "reads");
    assert_eq!(links[0]["source"], "f");
    assert_eq!(links[0]["target"], "a");
    assert_eq!(links[0]["distance"], 1);
    assert_eq!(links[1]["id"], "calls");
    assert_eq!(links[1]["distance"], 2);
    assert!(!output.contains("SELECT sum(amount)"));
    assert!(!output.contains("snippet"));

    let limited: Value =
        serde_json::from_str(&incoming("billing.summary", false, Some(1), true)).unwrap();
    assert_eq!(limited["found"], false);
    assert_eq!(limited["links"], json!([]));
    assert_eq!(limited["truncated"], true);
    assert!(
        incoming("billing.summary", false, Some(1), false)
            .contains("No recorded path to billing.summary within depth 1")
    );

    let unreachable: Value =
        serde_json::from_str(&incoming(r#"billing."Invoices".id"#, true, Some(2), true)).unwrap();
    assert_eq!(unreachable["found"], false);
    assert_eq!(unreachable["truncated"], false);
    assert_eq!(unreachable["links"], json!([]));

    let same: Value = serde_json::from_str(&incoming(column, true, None, true)).unwrap();
    assert_eq!(same["found"], true);
    assert_eq!(same["links"], json!([]));
    assert!(incoming(column, true, None, false).contains("0 hops"));

    let outgoing: Value = serde_json::from_str(
        &query
            .impact(
                "billing.summary",
                false,
                "outgoing",
                None,
                true,
                target(column, true),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(outgoing["destination"]["kind"], "column");
    let ids: Vec<_> = rows(&outgoing, "links")
        .iter()
        .map(|link| field(link, "id"))
        .collect();
    assert_eq!(ids, ["calls", "reads"]);
    assert!(
        query
            .impact(
                column,
                true,
                "incoming",
                None,
                false,
                target("billing.missing", false),
            )
            .is_err()
    );
}

#[test]
fn impact_object_scope_expands_reached_views_at_their_recorded_depth() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"m","schema":"reporting","name":"receivables","kind":"matview"}));
    snapshot["columns"].as_array_mut().unwrap().extend([
        json!({"id":"total","objectId":"v","name":"total","type":"numeric","position":1}),
        json!({"id":"outstanding","objectId":"m","name":"outstanding","type":"numeric","position":1}),
    ]);
    snapshot["relationships"].as_array_mut().unwrap().extend([
        json!({"id":"view_dependency","source":"m","target":"total","kind":"selects","provenance":"catalog"}),
        json!({"id":"cycle","source":"v","target":"outstanding","kind":"selects","provenance":"catalog"}),
        json!({"id":"downstream","source":"b","target":"outstanding","kind":"selects","provenance":"catalog"}),
    ]);
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    let object = "billing.invoice_total()";
    let options = ImpactOptions {
        object_scope: true,
        ..Default::default()
    };
    let report_at = |depth, options| {
        serde_json::from_str::<Value>(
            &query
                .impact(object, false, "incoming", depth, true, options)
                .unwrap(),
        )
        .unwrap()
    };
    let exact = report_at(None, Default::default());
    assert_eq!(rows(&exact, "links").len(), 1);
    assert!(exact.get("scopeExpansions").is_none());
    let broad = report_at(None, options);
    assert_eq!(broad["objectScope"], true);
    assert_eq!(
        broad["scopeExpansions"],
        json!([
            {
                "objectId":"v","objectName":"billing.summary","distance":1,
                "columns":[{"id":"total","name":"billing.summary.total","kind":"column"}]
            },
            {
                "objectId":"m","objectName":"reporting.receivables","distance":2,
                "columns":[{"id":"outstanding","name":"reporting.receivables.outstanding","kind":"column"}]
            }
        ])
    );
    let links: Vec<_> = rows(&broad, "links")
        .iter()
        .map(|row| (field(row, "id"), row["distance"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        links,
        [
            ("calls", 1),
            ("view_dependency", 2),
            ("cycle", 3),
            ("downstream", 3)
        ]
    );
    let limited = report_at(Some(1), options);
    assert_eq!(rows(&limited, "links").len(), 1);
    assert_eq!(limited["scopeExpansions"][0]["distance"], 1);
    assert_eq!(limited["truncated"], true);
    let text = query
        .impact(object, false, "incoming", None, false, options)
        .unwrap();
    assert!(text.contains("Object scope"));
    assert!(text.contains("billing.summary.total"));
    assert!(!text.contains("SELECT sum(amount)"));
    assert!(
        query
            .impact(object, false, "outgoing", None, false, options)
            .is_err()
    );
    assert!(
        query
            .impact(
                r#"billing."Invoices".amount"#,
                true,
                "incoming",
                None,
                false,
                options
            )
            .is_err()
    );
    assert!(
        query
            .impact(
                object,
                false,
                "incoming",
                None,
                false,
                ImpactOptions {
                    target: Some(("billing.summary", false)),
                    ..options
                },
            )
            .is_err()
    );
}

#[test]
fn redaction_marks_diagnostics_unknown_in_impact_and_review() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    snapshot["diagnostics"] = json!({
        "warnings": ["private warning"],
        "unresolved": [{"ownerId":"f","identifier":"EXECUTE\r","reason":"dynamic SQL","snippet":"private statement"}],
    });
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    let selector = r#"billing."Invoices".memo"#;
    let impact = |query: &Query<'_>, json| {
        query
            .impact(selector, true, "incoming", None, json, Default::default())
            .unwrap()
    };
    let json = impact(&query, true);
    let report: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["links"], json!([]));
    assert_eq!(
        report["diagnostics"],
        json!({
            "warningCount": 1,
            "unresolvedCount": 1,
            "unresolved": [{
                "ownerId": "f",
                "ownerName": "billing.invoice_total()",
                "identifier": "EXECUTE\r",
                "reason": "dynamic SQL",
            }],
        })
    );
    let text = impact(&query, false);
    assert!(text.contains("EXECUTE\\r"));
    assert!(!text.contains('\r'));
    for output in [json, text] {
        assert!(!output.contains("private"));
    }

    let mut redacted = Vec::new();
    redact(&bytes).unwrap().write(&mut redacted).unwrap();
    let query = read_query(&redacted).unwrap();
    let report: Value = serde_json::from_str(&impact(&query, true)).unwrap();
    assert_eq!(report["diagnostics"]["unresolvedCount"], 0);
    let notice = report["diagnostics"]["notice"].as_str().unwrap();
    let text = impact(&query, false);
    assert!(text.contains(notice) && !text.contains("0 warnings"));
    let review = query.review("DROP VIEW billing.summary").unwrap();
    assert_eq!(review["partial"], true);
    assert_eq!(review["issues"][0]["message"], notice);
    assert_eq!(review["changes"][0]["target"]["id"], "v");
}

#[test]
fn reports_match_normalized_snapshots_and_preserve_reference_evidence() {
    let input = std::str::from_utf8(QUOTED_INVOICES)
        .unwrap()
        .replace(
            r#""id": "f""#,
            r#""id":"f","detail":"private\n<\ud83d\udca1>""#,
        )
        .replace(
            "SELECT sum(amount)",
            "CrEaTe Or RePlAcE PrOcEdUrE sum(amount)",
        )
        .replace(
            r#""snippet": "sum(amount)""#,
            r#""snippet":"sum(\u0061mount)&""#,
        )
        .replace(r#""start": 11"#, r#""start":1.1e1"#)
        .replace(
            r#""id": "reads""#,
            r#""id":"reads","position":-0.0,"constraintId":"""#,
        );
    let bytes = input.as_bytes();
    let expected = read(bytes).unwrap();
    let query = read_query(bytes).unwrap();
    assert_eq!(
        query.find("Invoice_Total").unwrap(),
        "function\tbilling.invoice_total()\n"
    );
    let subject = "billing.invoice_total()";
    let refs_json = query.refs(subject, false, "outgoing", 2, true).unwrap();
    let impact_json = query
        .impact(subject, false, "outgoing", None, true, Default::default())
        .unwrap();
    let references: Value = serde_json::from_str(&refs_json).unwrap();
    let impact: Value = serde_json::from_str(&impact_json).unwrap();
    assert_eq!(references["object"], expected["objects"][1]);
    assert!(impact["object"].get("detail").is_none());
    let hop = &references["paths"][0][0];
    assert_eq!(hop["evidence"][0], expected["evidence"][0]);
    for edge in [hop, &impact["links"][0]] {
        assert_eq!(edge["id"], "reads");
        assert!(edge.get("position").is_none());
        assert!(edge.get("constraintId").is_none());
    }
    let normalized = serde_json::to_vec(&expected).unwrap();
    let normalized = read_query(&normalized).unwrap();
    for (selector, column, direction) in [
        ("billing.invoice_total()", false, "outgoing"),
        (
            r#"billing."Invoices".U&"!0061mount" UESCAPE '!'"#,
            true,
            "incoming",
        ),
        ("billing.\"Invoices\".id", true, "incoming"),
        (r#"@"\xff""#, false, "incoming"),
    ] {
        for json_output in [false, true] {
            assert_eq!(
                query.refs(selector, column, direction, 2, json_output),
                normalized.refs(selector, column, direction, 2, json_output),
            );
            assert_eq!(
                query.impact(
                    selector,
                    column,
                    direction,
                    None,
                    json_output,
                    Default::default()
                ),
                normalized.impact(
                    selector,
                    column,
                    direction,
                    None,
                    json_output,
                    Default::default()
                ),
            );
        }
    }

    for bytes in [b"{}x".as_slice(), b"[]", b"{}", b"\xff"] {
        assert_eq!(read_query(bytes).err(), read(bytes).err());
    }
}

#[test]
fn redact_and_validate_graph() {
    let mut s = read(QUOTED_INVOICES).unwrap();
    s["databaseIdentity"] = json!("f".repeat(64));
    s["objects"][0]["detail"] = json!("private");
    s["objects"][1]["kind"] = json!("procedure");
    let input = serde_json::to_vec(&s).unwrap();
    let mut out = Vec::new();
    redact(&input).unwrap().write(&mut out).unwrap();
    let redacted = read(&out).unwrap();
    assert!(redacted.get("databaseIdentity").is_none());
    assert!(redacted["objects"][0].get("detail").is_none());
    assert_eq!(redacted["definitions"], json!([]));
    assert_eq!(redacted["objects"][1]["kind"], "procedure");
    assert_eq!(
        out,
        [crate::wire::marshal_snapshot(&redacted), b"\n".to_vec()].concat()
    );
    s["relationships"][2]["position"] = json!(2);
    assert!(read(&serde_json::to_vec(&s).unwrap()).is_err());
}

#[test]
fn validation_distinguishes_id_kinds_and_duplicate_ids() {
    let original = read(QUOTED_INVOICES).unwrap();
    let mut snapshot = original.clone();
    snapshot["relationships"][2]["constraintId"] = json!("t");
    assert_eq!(
        validate(&snapshot).unwrap_err(),
        "invalid foreign key \"fk\""
    );

    let mut snapshot = original.clone();
    snapshot["relationships"][0]["target"] = json!("reads");
    assert_eq!(
        validate(&snapshot).unwrap_err(),
        "invalid relationship \"reads\""
    );

    let mut snapshot = original;
    snapshot["evidence"][0]["id"] = json!("a");
    assert_eq!(validate(&snapshot).unwrap_err(), "invalid evidence \"a\"");
}

#[test]
fn redaction_validates_strings_before_discarding_them() {
    let base = std::str::from_utf8(QUOTED_INVOICES).unwrap();
    let original = r#""snippet": "sum(amount)""#;
    let input = base
        .replace(r#""id": "t""#, r#""detail":"a\n\u00e9","id":"t""#)
        .replace(original, r#""snippet":"a\"b\n\ud83d\udca1""#);
    let mut exported = Vec::new();
    redact(input.as_bytes())
        .unwrap()
        .write(&mut exported)
        .unwrap();
    let snapshot = read(&exported).unwrap();
    assert!(snapshot["objects"][0].get("detail").is_none());
    assert_eq!(snapshot["evidence"], json!([]));

    let input = base.replace(original, r#""snippet":42,"snippet":"valid""#);
    assert!(read(input.as_bytes()).is_err());
    assert!(redact(input.as_bytes()).is_err());
}

#[test]
fn redaction_checks_discarded_fields_and_extensions() {
    let base = std::str::from_utf8(QUOTED_INVOICES).unwrap();
    let mut invalid_utf8 = base.as_bytes().to_vec();
    invalid_utf8.splice(1..1, b"\"ignored\":\"\xff\",".iter().copied());
    assert!(redact(&invalid_utf8).is_err());
    for input in [
        base.replace(r#""columns": ["#, r#""columns": [null,"#),
        base.replace(r#""id": "t""#, r#""detail":"old","id":"t","detail":42"#),
        base.replace(r#""snippet": "sum(amount)""#, r#""snippet":"\ud800""#),
        base.replace(r#""snippet": "sum(amount)""#, r#""snippet":"\x00""#),
        base.replace(
            r#""snippet": "sum(amount)""#,
            r#""snippet":"old","snippet":[]"#,
        ),
    ] {
        assert!(redact(input.as_bytes()).is_err());
        assert!(read(input.as_bytes()).is_err());
    }
}

#[test]
fn redaction_preserves_large_collections() {
    let mut snapshot = read(QUOTED_INVOICES).unwrap();
    for i in 0..2500 {
        let column = format!("column{i}");
        snapshot["columns"].as_array_mut().unwrap().push(json!({
            "id": column, "objectId": "t", "name": column, "position": i + 5, "type": "text",
        }));
        snapshot["relationships"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": format!("edge{i}"), "source": "f", "target": column, "kind": "reads",
                "provenance": "catalog",
            }));
    }
    let input = snapshot.to_string().replace(
        r#""name":"column2230""#,
        r#""name":"overwritten","ignored":{"extension":true},"name":"column2230""#,
    );
    let exported = redact(input.as_bytes()).unwrap();
    let mut actual = Vec::new();
    exported.write(&mut actual).unwrap();
    let mut expected = Vec::new();
    snapshot["definitions"] = json!([]);
    snapshot["evidence"] = json!([]);
    crate::wire::write_snapshot(&mut expected, &snapshot).unwrap();
    assert_eq!(actual, expected);
}
