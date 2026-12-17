use super::query::find;
use super::*;
use serde_json::{Value, json};

const COMMERCE: &[u8] = include_bytes!("../../../test/fixtures/commerce.pgviz.json");

fn read_query(bytes: &[u8]) -> Result<Query<'_>, String> {
    super::read_query(bytes, std::path::Path::new(""))
}

fn refs(
    s: &Value,
    selector: &str,
    column: bool,
    direction: &str,
    depth: usize,
    json: bool,
) -> Result<String, Vec<u8>> {
    query::refs(
        s,
        std::path::Path::new(""),
        selector,
        column,
        direction,
        depth,
        json,
    )
}

#[test]
fn clipping_checks_postgres_type_nodes_and_unicode_escape_literals() {
    let mut s = read(COMMERCE).unwrap();
    let name = "a".repeat(63);
    s["columns"][0]["name"] = json!(name);
    s["columns"][1]["type"] = json!(format!("unsyntax!!!!{}", "x".repeat(64)));
    s["objects"][1]["name"] = json!(format!("invoice_total(x {}.name%TYPE)", "z".repeat(64)));
    assert!(
        refs(
            &s,
            &format!("billing.\"Invoices\".{name}z"),
            true,
            "incoming",
            1,
            true
        )
        .is_ok()
    );
    let col = r#"billing."Invoices".U&"!006demo" UESCAPE E'!'"#;
    assert!(refs(&s, col, true, "incoming", 1, true).is_ok());
}

#[test]
fn malformed_json_and_lone_unicode_escapes_match_go_reader() {
    for (bytes, expected) in [
        (&b"\xff"[..], "invalid snapshot JSON: expected UTF-8"),
        (
            b"[]",
            "invalid snapshot JSON: json: cannot unmarshal array into Go value of type map[string]interface {}",
        ),
        (b"{}x", "invalid snapshot JSON: trailing data"),
        (b"{", "invalid snapshot JSON: unexpected EOF"),
        (b"", "invalid snapshot JSON: EOF"),
        (
            br#"{"x":0.}"#,
            "invalid snapshot JSON: invalid character '}' after decimal point in numeric literal",
        ),
        (
            br#"{"x":[1,]}"#,
            "invalid snapshot JSON: invalid character ']' looking for beginning of value",
        ),
    ] {
        assert_eq!(read(bytes).unwrap_err(), expected);
    }
    let base = std::str::from_utf8(COMMERCE).unwrap();
    let escaped = base.replace("\"commerce\"", r#""a\ud800b\udfff💡""#);
    assert_eq!(read(escaped.as_bytes()).unwrap()["database"], "a�b�💡");
    let deep = format!(
        r#"{{"ignored":{}0{},{}"#,
        "[".repeat(400),
        "]".repeat(400),
        &base[1..]
    );
    assert_eq!(read(deep.as_bytes()).unwrap(), read(COMMERCE).unwrap());
}

#[test]
fn open_validation_matches_the_owned_reader() {
    let escaped = std::str::from_utf8(COMMERCE)
        .unwrap()
        .replace("\"commerce\"", r#""a\ud800b""#);
    for bytes in [
        COMMERCE,
        escaped.as_bytes(),
        b"{}x",
        b"[]",
        b"{}",
        b"\xff",
        br#"{"graph":{}}"#,
    ] {
        assert_eq!(validate_for_open(bytes), read(bytes).map(|_| ()));
    }

    let mut snapshot = read(COMMERCE).unwrap();
    let edge = &mut snapshot["relationships"][0];
    *edge = Value::Array(
        Record::Relationship.fields()[..5]
            .iter()
            .map(|&field| edge[field].clone())
            .collect(),
    );
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    assert!(borrowed::decode(&bytes, SnapshotContent::Full).is_err());
    assert_eq!(
        validate_for_open(&bytes),
        Err("invalid snapshot: relationships: item 0: expected an object".into())
    );
}

#[test]
fn safe_integer_fields_use_correctly_rounded_float64_values() {
    let s = std::str::from_utf8(COMMERCE).unwrap();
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
    let mut snapshot = read(COMMERCE).unwrap();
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
fn selector_unicode_and_quoted_id_match_native_unicode_15() {
    let s = read(COMMERCE).unwrap();
    assert_eq!(
        refs(&s, "@bad", false, "bad", 0, true).unwrap_err(),
        b"invalid escaped selector"
    );
    assert_eq!(
        refs(&s, "@\"\"", false, "incoming", 1, true).unwrap_err(),
        b"refs requires exactly one of --column or --object"
    );
    assert!(refs(&s, "@id:'f'", false, "incoming", 1, true).is_ok());
    assert_eq!(
        refs(&s, r#"@"\xff""#, false, "incoming", 1, true).unwrap_err(),
        b"object not found: \xff"
    );
    let mut opaque = s.clone();
    opaque["objects"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"�","schema":"s","name":"opaque","kind":"table"}));
    assert!(refs(&opaque, r#"@"@id:\"\xff\"""#, false, "incoming", 1, true).is_ok());
    assert_eq!(
        refs(
            &opaque,
            r#"@"@id:\u0060\xff\u0060""#,
            false,
            "incoming",
            1,
            true
        )
        .unwrap_err(),
        b"object not found: @id:`\xff`"
    );
    assert_eq!(
        super::selectors::quote("\t\u{e000}\u{f0000}\u{200d}é"),
        "\"\\t\\ue000\\U000f0000\\u200dé\""
    );
    let mut renamed = s.clone();
    renamed["objects"][0]["name"] = json!("\u{a7cb}");
    assert_eq!(
        find(&renamed, "\u{0264}").unwrap(),
        "No matching objects or columns.\n"
    );
    assert_eq!(
        refs(&s, r#"@id:"\xff""#, false, "incoming", 1, true).unwrap_err(),
        br#"object not found: @id:"\xff""#
    );
}

#[test]
fn mismatched_compact_record_keeps_named_fields_and_validation_order() {
    let value = json!({"id":"c1_1","objectId":"r1","name":"n","type":"int","position":1});
    let bytes = serde_json::to_vec(&json!({"columns":[value]})).unwrap();
    let snapshot = borrowed::decode(&bytes, SnapshotContent::Full).unwrap();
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
fn snapshot_and_refs_follow_go_wire_order_and_escaping() {
    let s = json!({"format":"postgres-viz","version":1,"capturedAt":"2025-01-01T00:00:00Z",
        "database":"<>&\n\u{001c}\u{2028}\u{2029}é","schemas":{"include":null,"exclude":[]},
        "objects":[{"id":"a","kind":"table","name":"orders","schema":"s","detail":""}],
        "columns":[],"relationships":[],"definitions":[],"evidence":[],"diagnostics":{"unresolved":[],"warnings":[]}});
    let expected = concat!(
        r#"{"format":"postgres-viz","version":1,"capturedAt":"2025-01-01T00:00:00Z","database":"\u003c\u003e\u0026\n\u001c\u2028\u2029é","schemas":{"include":null,"exclude":[]},"objects":[{"id":"a","schema":"s","name":"orders","kind":"table"}],"columns":[],"relationships":[],"definitions":[],"evidence":[],"diagnostics":{"warnings":[],"unresolved":[]}}"#,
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
            r#"{"database":"\u003c\u003e\u0026\n\u001c\u2028\u2029é","object":{"id":"a","schema":"s","name":"orders","kind":"table"},"paths":[]}"#,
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
        let mut fixture: Value = serde_json::from_slice(COMMERCE).unwrap();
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
    let s = read(COMMERCE).unwrap();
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
fn impact_walks_actual_endpoints_in_both_directions() {
    let mut snapshot = read(COMMERCE).unwrap();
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
    let mut snapshot = read(COMMERCE).unwrap();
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
    let mut snapshot = read(COMMERCE).unwrap();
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
fn empty_impact_reports_snapshot_diagnostics_without_sql() {
    let mut snapshot = read(COMMERCE).unwrap();
    snapshot["diagnostics"] = json!({
        "warnings": ["private warning"],
        "unresolved": [{"ownerId":"f","identifier":"EXECUTE\r","reason":"dynamic SQL","snippet":"private statement"}],
    });
    let bytes = serde_json::to_vec(&snapshot).unwrap();
    let query = read_query(&bytes).unwrap();
    let selector = r#"billing."Invoices".memo"#;
    let json = query
        .impact(selector, true, "incoming", None, true, Default::default())
        .unwrap();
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
    let text = query
        .impact(selector, true, "incoming", None, false, Default::default())
        .unwrap();
    assert!(text.contains("EXECUTE\\r"));
    assert!(!text.contains('\r'));
    for output in [json, text] {
        assert!(!output.contains("private"));
    }

    let bytes = serde_json::to_vec(&structure(snapshot)).unwrap();
    let json = read_query(&bytes)
        .unwrap()
        .impact(selector, true, "incoming", None, true, Default::default())
        .unwrap();
    let report: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(report["diagnostics"]["unresolvedCount"], 0);
    assert!(report["diagnostics"]["notice"].is_string());
}

#[test]
fn compact_queries_match_owned_queries_with_full_reference_evidence() {
    let input = std::str::from_utf8(COMMERCE)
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
    let owned = read(bytes).unwrap();
    let compact = read_query(bytes).unwrap();
    assert!(matches!(compact.0, SnapshotData::Borrowed(_)));
    assert_eq!(
        compact.find("Invoice_Total").unwrap(),
        "procedure\tbilling.invoice_total()\n"
    );
    let fallback_input = input.replace(r#"\ud83d\udca1"#, r#"\ud800"#);
    let fallback_bytes = fallback_input.as_bytes();
    let fallback = read_query(fallback_bytes).unwrap();
    assert!(matches!(fallback.0, SnapshotData::Owned(_)));
    let fallback_owned = read(fallback_bytes).unwrap();
    for (query, expected) in [(compact, owned), (fallback, fallback_owned)] {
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
                    refs(&expected, selector, column, direction, 2, json_output),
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
                    impact::impact(
                        &expected,
                        std::path::Path::new(""),
                        (selector, column),
                        direction,
                        None,
                        json_output,
                        Default::default()
                    ),
                );
            }
        }
    }

    for bytes in [b"{}x".as_slice(), b"[]", b"{}", b"\xff"] {
        assert_eq!(read_query(bytes).err(), read(bytes).err());
    }
}

#[test]
fn redact_and_validate_graph() {
    let mut s = read(COMMERCE).unwrap();
    s["databaseIdentity"] = json!("f".repeat(64));
    s["objects"][0]["detail"] = json!("private");
    s["definitions"][0]["sql"] = json!("CrEaTe Or RePlAcE PrOcEdUrE billing.invoice_total()");
    normalize_procedures(&mut s);
    let redacted = structure(s.clone());
    assert!(redacted.get("databaseIdentity").is_none());
    assert!(redacted["objects"][0].get("detail").is_none());
    assert_eq!(redacted["definitions"], json!([]));
    assert_eq!(redacted["objects"][1]["kind"], "procedure");
    assert!(read(&serde_json::to_vec(&redacted).unwrap()).is_ok());
    let mut out = Vec::new();
    s["objects"][1]["kind"] = json!("function");
    let input = serde_json::to_vec(&s).unwrap();
    let export = read_structure(&input).unwrap();
    assert!(matches!(export.0, SnapshotData::Borrowed(_)));
    export.write(&mut out).unwrap();
    assert_eq!(
        out,
        [crate::wire::marshal_snapshot(&redacted), b"\n".to_vec()].concat()
    );
    s["relationships"][2]["position"] = json!(2);
    assert!(read(&serde_json::to_vec(&s).unwrap()).is_err());
}

#[test]
fn validation_distinguishes_id_kinds_and_duplicate_ids() {
    let original = read(COMMERCE).unwrap();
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
fn structure_reader_discards_redacted_strings_after_checking_them() {
    let base = std::str::from_utf8(COMMERCE).unwrap();
    let original = r#""snippet": "sum(amount)""#;
    let input = base
        .replace(r#""id": "t""#, r#""detail":"a\n\u00e9","id":"t""#)
        .replace(original, r#""snippet":"a\"b\n\ud83d\udca1""#);
    let snapshot = borrowed::decode(input.as_bytes(), SnapshotContent::Structure).unwrap();
    let object = &rows(&snapshot, "objects")[0];
    let evidence = &rows(&snapshot, "evidence")[0];
    assert!(object.get("detail").is_none());
    assert_eq!(evidence["snippet"].as_str(), Some(""));
    assert!(matches!(
        read_structure(input.as_bytes()).unwrap().0,
        SnapshotData::Borrowed(_)
    ));

    let input = base.replace(original, r#""snippet":42,"snippet":"valid""#);
    assert!(borrowed::decode(input.as_bytes(), SnapshotContent::Structure).is_err());
    assert!(matches!(
        read_structure(input.as_bytes()).unwrap().0,
        SnapshotData::Owned(_)
    ));
}

#[test]
fn structure_export_preserves_reader_and_wire_compatibility() {
    let base = std::str::from_utf8(COMMERCE).unwrap();
    let non_object_row = base.replace(r#""columns": ["#, r#""columns": [null,"#);
    let mut invalid_utf8 = base.as_bytes().to_vec();
    invalid_utf8.splice(1..1, b"\"ignored\":\"\xff\",".iter().copied());
    let deep = format!(
        r#"{{"ignored":{}0{},{}"#,
        "[".repeat(400),
        "]".repeat(400),
        &base[1..]
    );
    for input in [
        base.as_bytes(),
        base.replace("\"version\": 1", "\"version\": 1.00000000000000009")
            .as_bytes(),
        base.replace("\"version\": 1", "\"version\": 9007199254740992")
            .as_bytes(),
        base.replace("\"commerce\"", r#""a\ud800b\udfff💡<>&""#)
            .as_bytes(),
        format!(r#"{{"data\u0062ase":"overwritten",{}"#, &base[1..]).as_bytes(),
        format!(
            r#"{{"objects":false,"\u0067raph":{{}},"ignored":1e999,{}}}"#,
            &base[1..base.trim_end().len() - 1]
        )
        .as_bytes(),
        deep.as_bytes(),
        non_object_row.as_bytes(),
        base.replace(r#""id": "t""#, r#""detail":"old","id":"t","detail":42"#)
            .as_bytes(),
        base.replace(r#""id": "t""#, r#""detail":42,"id":"t","detail":"new""#)
            .as_bytes(),
        base.replace(r#""snippet": "sum(amount)""#, r#""snippet":"\ud800""#)
            .as_bytes(),
        base.replace(r#""snippet": "sum(amount)""#, r#""snippet":"\x00""#)
            .as_bytes(),
        base.replace(
            r#""snippet": "sum(amount)""#,
            r#""snippet":"old","snippet":[]"#,
        )
        .as_bytes(),
        &invalid_utf8,
        b"{}x",
        br#"{"graph":{}}"#,
    ] {
        let expected = read_validated(input).map(|mut snapshot| {
            normalize_procedures(&mut snapshot);
            let mut out = Vec::new();
            crate::wire::write_snapshot(&mut out, &structure(snapshot)).unwrap();
            out
        });
        let actual = read_structure(input).map(|snapshot| {
            let mut out = Vec::new();
            snapshot.write(&mut out).unwrap();
            out
        });
        assert_eq!(actual, expected);
    }
}

#[test]
fn structure_export_preserves_rows_across_shared_chunks() {
    let mut snapshot = read(COMMERCE).unwrap();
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
    let exported = read_structure(input.as_bytes()).unwrap();
    let SnapshotData::Borrowed(node) = &exported.0 else {
        panic!("expected a borrowed export");
    };
    let objects = node["objects"].as_array().unwrap();
    assert!(matches!(
        (&objects[0], &objects[1]),
        (borrowed::Node::SharedObject(_, first, _), borrowed::Node::SharedObject(_, second, _))
            if std::rc::Rc::ptr_eq(first, second)
    ));
    let mut actual = Vec::new();
    exported.write(&mut actual).unwrap();
    let mut expected = Vec::new();
    crate::wire::write_snapshot(&mut expected, &structure(snapshot)).unwrap();
    assert_eq!(actual, expected);
}
