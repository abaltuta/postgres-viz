use super::*;
use serde_json::{Value, json};

const COMMERCE: &[u8] = include_bytes!("../../../test/fixtures/commerce.pgviz.json");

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
    assert!(matches!(export.0, StructureData::Borrowed(_)));
    export.write(&mut out).unwrap();
    assert_eq!(
        out,
        [crate::wire::marshal_snapshot(&redacted), b"\n".to_vec()].concat()
    );
    s["relationships"][2]["position"] = json!(2);
    assert!(read(&serde_json::to_vec(&s).unwrap()).is_err());
}

#[test]
fn structure_export_preserves_reader_and_wire_compatibility() {
    let base = std::str::from_utf8(COMMERCE).unwrap();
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
