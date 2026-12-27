use super::{Source, State, Value, array};

#[test]
fn calls_distinguish_column_and_whole_row_overloads() {
    use super::super::{Parser, analyze, query, tests::fixture};
    use super::text;
    use serde_json::json;

    for body in [
        "BEGIN PERFORM s.pick(e.actor) FROM s.events e; PERFORM s.pick(e) FROM s.events e; END",
        "DECLARE rec s.events%ROWTYPE; BEGIN PERFORM s.pick(rec.actor); PERFORM s.pick(rec); END",
    ] {
        let mut cap = fixture("plpgsql", body);
        cap.metadata.push((
            "rowtype_relation".into(),
            json!({"schema":"s","name":"events","relation":"r1"}),
        ));
        cap.snapshot["columns"][1]["typeOID"] = json!("23");
        cap.metadata
            .push(("type_shape".into(), json!({"relation":"r1","oid":"50001"})));
        // A competing cast requires resolving the exact input type for each call.
        cap.metadata.extend(crate::catalog::call_type_fixture(&[
        r#"{"schema":"s","name":"pick","oid":"50002","castTarget":true,"visible":false,"stringType":false}"#,
    ]));
        for (id, oid) in [("scalar", "23"), ("whole", "50001")] {
            cap.metadata.push((
            "routine".into(),
            json!({"id":id,"kind":"f","schema":"s","name":"pick","inputCount":1,"inputTypes":oid,"argTypes":[oid]}),
        ));
        }
        let result = analyze(&query::Catalog::new(&cap), &mut Parser::for_test()).unwrap();
        assert!(result.diagnostics.is_empty());
        let targets: Vec<_> = result
            .edges
            .iter()
            .filter(|edge| edge["kind"] == "calls")
            .map(|edge| text(edge, "target"))
            .collect();
        assert_eq!(targets, ["scalar", "whole"]);
    }
}

fn names(v: &Value) -> Option<Vec<&str>> {
    v.as_array()?
        .iter()
        .map(|x| {
            x["String"]["sval"]
                .as_str()
                .or_else(|| x.get("A_Star").map(|_| "*"))
        })
        .collect()
}

impl State<'_, '_> {
    pub(super) fn procedure(
        &mut self,
        parser: &mut super::Parser,
        f: &Value,
        source: Source,
    ) -> Option<()> {
        let parts = names(&f["funcname"])?;
        let catalog = self.catalog.calls();
        let (diags, target) = catalog.procedure(self.capture, self.routine, f)?;
        self.result.diagnostics.extend(diags);
        let Some((id, slots)) = target else {
            return self.scoped_query(parser, source, &f["args"]);
        };
        self.proof(
            "calls",
            &id,
            &source,
            f["location"].as_u64()? as usize,
            &parts,
        )?;
        let mut inputs = Vec::new();
        for (arg, (_, mode)) in array(&f["args"]).iter().zip(slots) {
            let arg = arg["NamedArgExpr"].get("arg").unwrap_or(arg);
            if matches!(mode.as_str(), "o" | "b") {
                if arg.get("ParamRef").is_some() {
                    if mode == "o" {
                        continue;
                    }
                } else if let Some(column) = arg.get("ColumnRef") {
                    let parts = names(&column["fields"])?;
                    let (name, field) = match parts.as_slice() {
                        [name] => (name.to_string(), None),
                        [label, var] if self.variables.contains_key(&format!("{label}\0{var}")) => {
                            (format!("{label}\0{var}"), None)
                        }
                        [var, field] => (var.to_string(), Some(*field)),
                        [label, var, field] => (format!("{label}\0{var}"), Some(*field)),
                        _ => return None,
                    };
                    if self.variables.contains_key(&name) {
                        if self.trigger_vars.contains(&name) && (field.is_some() || name == "new") {
                            self.modifies(field)?;
                        }
                        if mode == "o" {
                            continue;
                        }
                    }
                }
            }
            inputs.push(arg.clone());
        }
        self.scoped_query(parser, source, &Value::Array(inputs))
    }
}
