use super::*;

#[derive(Clone, Default)]
pub(super) struct Shape {
    pub(super) oid: String,
    pub(super) fields: Option<Arc<Vec<ResolvedColumn>>>,
}

impl Shape {
    pub(super) fn merge_type(&mut self, other: &Self) {
        if self.oid != other.oid {
            self.oid.clear();
        }
        self.fields = None;
    }
}

fn common<'a>(a: &Resolver, inputs: impl IntoIterator<Item = &'a Value>, scope: &Scope) -> Shape {
    let mut inferred = None;
    let mut base_only = false;
    for input in inputs {
        let current = shape(a, input, scope);
        if current.oid.is_empty() {
            let literal = &input["A_Const"];
            if input.is_null() || literal["isnull"] == true || !literal["sval"].is_null() {
                base_only = true;
                continue;
            }
            return Shape::default();
        }
        inferred = Some(match inferred {
            None => current.oid,
            Some(previous) if previous == current.oid => previous,
            Some(previous) if a.calls.base(&previous) == a.calls.base(&current.oid) => {
                a.calls.base(&previous).into()
            }
            Some(_) => return Shape::default(),
        });
    }
    let mut oid = inferred.unwrap_or_default();
    if base_only {
        oid = a.calls.base(&oid).into();
    }
    Shape { oid, fields: None }
}

fn catalog_shape<'a>(a: &'a Resolver, oid: &str) -> Option<&'a Value> {
    a.calls.shapes.get(a.calls.base(oid)).copied()
}

fn declared_fields(a: &Resolver, oid: &str) -> Option<Arc<Vec<ResolvedColumn>>> {
    let shape = catalog_shape(a, oid)?;
    if let Some(relation) = shape["relation"].as_str()
        && let Some(columns) = a.catalog.resolved_columns(relation)
    {
        return Some(columns.clone());
    }
    let fields = shape["fields"].as_array()?;
    Some(Arc::new(
        fields
            .iter()
            .map(|field| ResolvedColumn {
                name: super::field(field, "name").into(),
                shape: Shape {
                    oid: super::field(field, "typeOID").into(),
                    fields: None,
                },
                ..ResolvedColumn::default()
            })
            .collect(),
    ))
}

fn sources(v: &Value, scope: &Scope) -> Vec<String> {
    if let Some(col) = v.get("ColumnRef") {
        return scope.source_ids(&names(&col["fields"])).unwrap_or_default();
    }
    let children: Vec<_> = if let Some(array) = v.as_array() {
        array.iter().collect()
    } else if let Some(object) = v.as_object() {
        object
            .values()
            .filter(|v| v.is_object() || v.is_array())
            .collect()
    } else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for child in children {
        merge(&mut result, sources(child, scope));
    }
    result
}

pub(super) fn shape(a: &Resolver, v: &Value, scope: &Scope) -> Shape {
    if let Some(link) = v.get("SubLink") {
        return link_shape(a, link).unwrap_or_default();
    }
    if let Some(node) = v.get("CoalesceExpr").or_else(|| v.get("MinMaxExpr")) {
        return common(a, list(&node["args"]), scope);
    }
    if let Some(node) = v.get("CaseExpr") {
        let values = std::iter::once(&node["defresult"]).chain(
            list(&node["args"])
                .iter()
                .map(|arm| &arm["CaseWhen"]["result"]),
        );
        return common(a, values, scope);
    }
    if let Some(node) = v.get("A_ArrayExpr") {
        let mut result = common(a, list(&node["elements"]), scope);
        if catalog_shape(a, &result.oid).is_none_or(|shape| field(shape, "element").is_empty()) {
            result.oid = catalog_shape(a, &result.oid)
                .map(|shape| field(shape, "array").into())
                .unwrap_or_default();
        }
        return result;
    }
    if let Some(node) = v
        .get("A_Expr")
        .filter(|node| node["kind"] == "AEXPR_NULLIF")
    {
        let result = shape(a, &node["lexpr"], scope);
        if catalog_shape(a, &result.oid).is_some_and(|shape| !field(shape, "relation").is_empty()) {
            return Shape {
                oid: result.oid,
                fields: None,
            };
        }
        return Shape::default();
    }
    if let Some(node) = v.get("CollateClause") {
        return shape(a, &node["arg"], scope);
    }
    if let Some(row) = v.get("RowExpr") {
        let fields = list(&row["args"])
            .iter()
            .enumerate()
            .map(|(index, arg)| ResolvedColumn {
                name: format!("f{}", index + 1),
                source_ids: sources(arg, scope),
                shape: shape(a, arg, scope),
                ..ResolvedColumn::default()
            })
            .collect();
        return Shape {
            oid: oid::RECORD.into(),
            fields: Some(Arc::new(fields)),
        };
    }
    if let Some(cast) = v.get("TypeCast") {
        let oid = calls::raw_type(a, v).unwrap_or_default();
        let previous = shape(a, &cast["arg"], scope);
        if previous.oid == oid {
            return previous;
        }
        let mut result = Shape {
            oid: oid.into(),
            fields: None,
        };
        if a.mode == Mode::View
            && previous.oid == oid::RECORD
            && let Some(mut fields) = previous.fields
            && let Some(declared) = declared_fields(a, oid)
            && fields.len() == declared.len()
        {
            for (field, target) in Arc::make_mut(&mut fields).iter_mut().zip(declared.iter()) {
                field.name.clone_from(&target.name);
                if field.shape.oid != target.shape.oid {
                    field.shape.clone_from(&target.shape);
                }
            }
            result.fields = Some(fields);
        }
        return result;
    }
    if let Some(reference) = v.get("ColumnRef")
        && let Some(ColumnMatch::Known(column)) = scope.column(&names(&reference["fields"]))
    {
        return column.shape.clone();
    }
    if let Some(row_source) = calls::whole_row_source(v, scope) {
        return Shape {
            oid: if row_source.row_type.is_empty() {
                oid::RECORD.into()
            } else {
                row_source.row_type.clone()
            },
            fields: (!row_source.unknown).then(|| row_source.columns.clone()),
        };
    }
    if let Some(indirection) = v.get("A_Indirection") {
        return walk(a, indirection, scope)
            .map(|(shape, _)| shape)
            .unwrap_or_default();
    }
    Shape {
        oid: calls::expression_type(a, v, scope).unwrap_or_default(),
        fields: None,
    }
}

// Consecutive subscripts address one multidimensional array. Each field is a separate step.
fn indirection_steps(steps: &[Value]) -> impl Iterator<Item = &[Value]> {
    steps.chunk_by(|a, b| a.get("A_Indices").is_some() && b.get("A_Indices").is_some())
}

fn index_type(a: &Resolver, current: &mut Shape, indexes: &[Value]) {
    current.fields = None;
    if !indexes
        .iter()
        .any(|index| index["A_Indices"]["is_slice"] == true)
    {
        current.oid = catalog_shape(a, &current.oid)
            .map(|shape| field(shape, "element").to_owned())
            .unwrap_or_default();
    }
}

fn field_column<'a>(fields: &'a [ResolvedColumn], name: &str) -> Option<&'a ResolvedColumn> {
    let mut matches = fields.iter().filter(|field| field.name == name);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn walk(a: &Resolver, n: &Value, scope: &Scope) -> Option<(Shape, bool)> {
    let mut current = shape(a, &n["arg"], scope);
    let mut set_method = false;
    for step in indirection_steps(list(&n["indirection"])) {
        if step[0].get("A_Indices").is_some() {
            index_type(a, &mut current, step);
            continue;
        }
        let name = step[0]["String"]["sval"].as_str()?;
        let declared = declared_fields(a, &current.oid);
        let selected = current
            .fields
            .as_deref()
            .and_then(|fields| field_column(fields, name))
            .or_else(|| field_column(declared.as_deref()?, name));
        if let Some(field) = selected {
            current = field.shape.clone();
        } else if let Some((oid, set)) = calls::method_shape(a, name, &current.oid) {
            current = Shape { oid, fields: None };
            set_method |= set;
        } else {
            current = Shape::default();
        }
    }
    Some((current, set_method))
}

pub(super) fn set_method(a: &Resolver, expr: &Value, scope: &Scope) -> bool {
    if let Some(indirection) = expr.get("A_Indirection") {
        return walk(a, indirection, scope).is_some_and(|(_, set)| set);
    }
    let parts = names(&expr["ColumnRef"]["fields"]);
    let Some((&name, qualifier)) = parts.split_last() else {
        return false;
    };
    let Some(row) = scope.qualified_source(qualifier) else {
        return false;
    };
    !row.unknown
        && !row.columns.iter().any(|column| column.name == name)
        && calls::method_shape(a, name, &row.row_type).is_some_and(|(_, set)| set)
}

pub(super) fn expression_type(a: &Resolver, arg: &Value, scope: &Scope) -> Option<String> {
    let result = if let Some(link) = arg.get("SubLink") {
        link_shape(a, link)?
    } else {
        walk(a, arg.get("A_Indirection")?, scope)?.0
    };
    (!result.oid.is_empty()).then_some(result.oid)
}

fn link_shape(a: &Resolver, link: &Value) -> Option<Shape> {
    a.scalar_shapes.get(&link["location"].as_i64()?).cloned()
}

pub(super) fn remember_sublink(a: &mut Resolver, link: &Value, column: &ResolvedColumn) {
    if let Some(location) = link["location"].as_i64() {
        let mut shape = column.shape.clone();
        if link["subLinkType"] == "ARRAY_SUBLINK" {
            shape = Shape {
                oid: catalog_shape(a, &shape.oid)
                    .map(|shape| field(shape, "array").into())
                    .unwrap_or_default(),
                fields: None,
            };
        }
        a.scalar_shapes.insert(location, shape);
    }
}

pub(super) fn indirection(a: &mut Resolver, n: &Value, scope: &Scope) -> Option<Vec<String>> {
    let arg = &n["arg"];
    let mut source = names(&arg["ColumnRef"]["fields"]);
    let unknown = json!({"location": -1});
    let mut leaf = arg;
    while let Some(nested) = leaf.get("A_Indirection") {
        leaf = &nested["arg"];
    }
    let at = leaf
        .get("ColumnRef")
        .or_else(|| leaf.get("ParamRef"))
        .unwrap_or(&unknown);
    let steps = list(&n["indirection"]);
    let parameter = arg["ParamRef"]["number"]
        .as_u64()
        .map(|number| format!("${number}"));
    let simple = parameter.as_deref().or(match source.as_slice() {
        [name] => Some(*name),
        _ => None,
    });
    if let (Some(base), [step]) = (simple, steps)
        && let Some(key) = step["String"]["sval"].as_str()
        && let Some(ids) = a
            .param(&[base, key])
            .or_else(|| scope.source_ids(&[base, key]))
    {
        a.read_ids(&ids, at, &[base, key])?;
        return Some(ids);
    }

    let mut ids = a.expr(arg, scope)?;
    let mut current = shape(a, arg, scope);
    for step in indirection_steps(steps) {
        if step[0].get("A_Indices").is_some() {
            for index in step {
                merge(&mut ids, a.children(&index["A_Indices"], scope)?);
            }
            index_type(a, &mut current, step);
            source.clear();
            continue;
        }
        let name = step[0]["String"]["sval"].as_str()?;
        if !source.is_empty() {
            source.push(name);
        }
        if let Some(field) = current
            .fields
            .as_deref()
            .and_then(|fields| field_column(fields, name))
        {
            ids.clone_from(&field.source_ids);
            current = field.shape.clone();
            continue;
        }
        let declared = declared_fields(a, &current.oid);
        if let Some(field) = declared
            .as_deref()
            .and_then(|fields| field_column(fields, name))
        {
            if a.mode != Mode::View {
                a.read_ids(&field.source_ids, at, &[])?;
            }
            current = field.shape.clone();
        } else {
            let parts = if source.is_empty() {
                &[name][..]
            } else {
                &source
            };
            if !current.oid.is_empty() {
                let method_at = if source.is_empty() { &unknown } else { at };
                calls::method(a, parts, &current.oid, method_at)?;
            }
            current = calls::method_shape(a, name, &current.oid)
                .map(|(oid, _)| Shape { oid, fields: None })
                .unwrap_or_default();
        }
    }
    Some(ids)
}
