use super::*;

fn analyze(input: &Capture) -> (Vec<Value>, Vec<Value>) {
    let mut result = AnalysisResult::default();
    views(&Catalog::new(input), &mut Parser::for_test(), &mut result).unwrap();
    (result.edges, result.proofs)
}

#[test]
fn records_column_reads_and_lineage_for_a_scalar_projection() {
    let input = Capture {
        version: 160000,
        metadata: vec![],
        snapshot: json!({"objects":[{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
      "columns":[{"id":"c1","name":"x","objectId":"r1","position":1},{"id":"c2","name":"y","objectId":"r2","position":1}],
      "relationships":[{"id":"selects|r2|c1","source":"r2","target":"c1","kind":"selects","provenance":"catalog"}],
      "definitions":[{"ownerId":"r2","sql":" SELECT x + 1 AS y FROM s.tbl;"}]}),
    };
    let (rels, proofs) = analyze(&input);
    let rel = rels.into_iter().next().unwrap();
    let proof = proofs.into_iter().next().unwrap();
    assert_eq!(rel["id"].as_str(), Some("selects|c2|c1"));
    assert_eq!(proof["start"].as_i64(), Some(8));
    assert_eq!(proof["end"].as_i64(), Some(9));
}

#[test]
fn projection_generates_canonical_ids() {
    let snapshot = json!({
        "objects": [{"id":"r1","schema":"s","name":"tbl","kind":"table"},{"id":"r2","schema":"s","name":"v","kind":"view"}],
        "columns": [{"id":"cα","name":"x","objectId":"r1","position":1},{"id":"cβ","name":"y","objectId":"r2","position":1}],
        "relationships": [{"id":"selects|r2|cα","source":"r2","target":"cα","kind":"selects","provenance":"catalog"}],
        "definitions": [{"ownerId":"r2","sql":"SELECT x + x AS y FROM s.tbl;"}]
    });
    let input = Capture {
        snapshot,
        version: 160000,
        metadata: Vec::new(),
    };
    let (edges, proofs) = analyze(&input);
    assert_eq!(edges.len(), 1);
    let edge = &edges[0];
    assert_eq!(edge["source"], "cβ");
    assert_eq!(edge["target"], "cα");
    assert_eq!(edge["id"].as_str(), Some("selects|cβ|cα"));
    assert_eq!(proofs.len(), 2);
    for (proof, id) in proofs.iter().zip(["e0", "e1"]) {
        assert_eq!(proof["id"].as_str(), Some(id));
        assert_eq!(proof["relationshipId"].as_str(), Some("selects|r2|cα"));
    }
}

#[test]
fn joined_columns_and_filter_have_distinct_evidence_and_lineage() {
    let input = Capture {
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[{"id":"a","schema":"s","name":"a","kind":"table"},{"id":"b","schema":"s","name":"b","kind":"table"},{"id":"v","schema":"s","name":"v","kind":"view"}],
            "columns":[{"id":"a_id","objectId":"a","name":"id","position":1},{"id":"b_id","objectId":"b","name":"id","position":1},{"id":"v_id","objectId":"v","name":"id","position":1}],
            "relationships":[{"id":"selects|v|a_id","source":"v","target":"a_id","kind":"selects","provenance":"catalog"},{"id":"selects|v|b_id","source":"v","target":"b_id","kind":"selects","provenance":"catalog"}],
            "definitions":[{"ownerId":"v","sql":"SELECT x.id FROM s.a x JOIN s.b y ON x.id = y.id WHERE y.id > 0;"}]
        }),
    };
    let (rels, proofs) = analyze(&input);
    assert_eq!(
        rels.iter().map(|r| &r["target"]).collect::<Vec<_>>(),
        [&json!("a_id")]
    );
    assert_eq!(
        proofs
            .iter()
            .map(|p| field(p, "relationshipId"))
            .collect::<Vec<_>>(),
        [
            "selects|v|a_id",
            "selects|v|b_id",
            "selects|v|a_id",
            "selects|v|b_id"
        ]
    );
}

#[test]
fn nested_row_field_keeps_the_schema_qualified_outer_column() {
    let input = Capture {
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[
                {"id":"a","schema":"s","name":"tbl","kind":"table"},
                {"id":"b","schema":"t","name":"tbl","kind":"table"},
                {"id":"v","schema":"s","name":"v","kind":"view"}
            ],
            "columns":[
                {"id":"ax","objectId":"a","name":"x","position":1},
                {"id":"bx","objectId":"b","name":"x","position":1},
                {"id":"vy","objectId":"v","name":"y","position":1}
            ],
            "relationships":[
                {"id":"selects|v|ax","source":"v","target":"ax","kind":"selects","provenance":"catalog"},
                {"id":"selects|v|bx","source":"v","target":"bx","kind":"selects","provenance":"catalog"}
            ],
            "definitions":[{"ownerId":"v","sql":"SELECT (SELECT (ROW(s.tbl.x, t.tbl.x)).f1 FROM t.tbl LIMIT 1) AS y FROM s.tbl"}]
        }),
    };
    let (edges, _) = analyze(&input);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0]["id"], "selects|vy|ax");
}

#[test]
fn interleaved_columns_preserve_projection_order() {
    let mut input = Capture {
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[
                {"id":"a","schema":"s","name":"tbl","kind":"table"},
                {"id":"v","schema":"s","name":"v","kind":"view"}
            ],
            "columns":[
                {"id":"a1","objectId":"a","name":"x","position":1},
                {"id":"v1","objectId":"v","name":"x","position":1},
                {"id":"a2","objectId":"a","name":"y","position":2},
                {"id":"v2","objectId":"v","name":"y","position":2}
            ],
            "relationships":[
                {"id":"selects|v|a2","source":"v","target":"a2","kind":"selects","provenance":"catalog"},
                {"id":"selects|v|a1","source":"v","target":"a1","kind":"selects","provenance":"catalog"}
            ],
            "definitions":[{"ownerId":"v","sql":"SELECT x, y FROM s.tbl;"}]
        }),
    };
    let interleaved = analyze(&input);
    assert_eq!(interleaved.0[0]["id"], "selects|v1|a1");
    assert_eq!(interleaved.0[1]["id"], "selects|v2|a2");

    input.snapshot["columns"]
        .as_array_mut()
        .unwrap()
        .sort_by(|a, b| field(a, "objectId").cmp(field(b, "objectId")));
    assert_eq!(analyze(&input), interleaved);
}

#[test]
fn numbered_tables_have_distinct_lineage_and_evidence() {
    let input = Capture {
        version: 160000,
        metadata: vec![],
        snapshot: json!({
            "objects":[
                {"id":"a","schema":"s","name":"tbl_9","kind":"table"},
                {"id":"b","schema":"s","name":"tbl_10","kind":"table"},
                {"id":"x","schema":"s","name":"view_x","kind":"view"},
                {"id":"y","schema":"s","name":"view_y","kind":"matview"}
            ],
            "columns":[
                {"id":"a1","objectId":"a","name":"id","position":1},
                {"id":"b1","objectId":"b","name":"id","position":1},
                {"id":"x1","objectId":"x","name":"label","position":1},
                {"id":"y1","objectId":"y","name":"label","position":1}
            ],
            "relationships":[
                {"id":"selects|x|a1","source":"x","target":"a1","kind":"selects","provenance":"catalog"},
                {"id":"selects|y|b1","source":"y","target":"b1","kind":"selects","provenance":"catalog"}
            ],
            "definitions":[
                {"ownerId":"x","sql":"SELECT '🐘' = id AS label FROM s.tbl_9;"},
                {"ownerId":"y","sql":"SELECT '🐘' = id AS label FROM s.tbl_10;"}
            ]
        }),
    };
    let sql = |index: usize| {
        input.snapshot["definitions"][index]["sql"]
            .as_str()
            .unwrap()
    };
    let (rels, proofs) = analyze(&input);
    assert_eq!(rels[0]["id"], "selects|x1|a1");
    assert_eq!(rels[1]["id"], "selects|y1|b1");
    assert_eq!(proofs[0]["start"], 14);
    assert_eq!(proofs[0]["relationshipId"], "selects|x|a1");
    assert_eq!(proofs[0]["snippet"], sql(0));
    assert_eq!(proofs[1]["start"], 14);
    assert_eq!(proofs[1]["relationshipId"], "selects|y|b1");
    assert_eq!(proofs[1]["snippet"], sql(1));
}
