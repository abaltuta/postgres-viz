package analysis

import "postgres-viz/internal/snapshot"

func (a *analyzer) castOrigins(cast node, s *scope) columnOrigins {
	origins := a.expr(cast["arg"], s)
	previous := origins.typ
	origins.typ = a.castType(child(cast, "typeName"))
	if origins.record == nil || origins.typ == previous {
		return origins
	}
	// An anonymous row constructor is coerced to a named composite by position.
	if a.view && previous == recordOID && !origins.record.unknownWidth {
		shape := a.typeShape(origins.typ)
		cols := a.cols[shape.Relation]
		width := max(len(cols), len(shape.Fields))
		if width > 0 && width == len(origins.record.columns) {
			b := binding{rowType: origins.typ, columns: make([]output, width)}
			for i := range b.columns {
				var name, typ string
				if len(cols) > 0 {
					name, typ = cols[i].Name, a.s.ColumnTypes[cols[i].ID]
				} else {
					name, typ = shape.Fields[i].Name, shape.Fields[i].TypeOID
				}
				field := origins.record.columns[i].columnOrigins
				if typ != field.typ {
					field.typ, field.record = typ, nil
				}
				b.columns[i] = output{name: name, columnOrigins: field}
			}
			origins.record = &b
			return origins
		}
	}
	origins.record = nil
	return origins
}

func (a *analyzer) typeShape(oid string) snapshot.TypeShape {
	return a.s.TypeShapes[a.baseType(oid)]
}

func (a *analyzer) baseType(oid string) string {
	for base := a.s.TypeShapes[oid].Base; base != ""; base = a.s.TypeShapes[oid].Base {
		oid = base
	}
	return oid
}

func (a *analyzer) indirectField(ind node, s *scope) columnOrigins {
	origins := a.expr(ind["arg"], s)
	origins.setMethod = false
	oid := origins.typ
	record := origins.record
	loc := indirectionStart(ind["arg"])
	source := names(child(ind, "arg", "ColumnRef")["fields"])
	steps := items(ind["indirection"])
	for len(steps) > 0 {
		if child(steps[0], "A_Indices") != nil {
			source = nil
			record = nil
			// Consecutive subscripts address dimensions of the same PostgreSQL
			// array. If any dimension slices, the result stays an array.
			slice := false
			for len(steps) > 0 && child(steps[0], "A_Indices") != nil {
				index := child(steps[0], "A_Indices")
				slice = slice || index["is_slice"] == true
				origins.append(a.expr(index, s))
				steps = steps[1:]
			}
			element := a.typeShape(oid).Element
			if !slice || element == "" {
				oid = element
			}
			continue
		}
		name := str(child(steps[0], "String"), "sval")
		steps = steps[1:]
		operandType := oid
		operandRecord := record
		relation := a.typeShape(operandType).Relation
		oid = ""
		record = nil
		if len(source) > 0 {
			source = append(source, name)
		}
		if operandRecord != nil {
			field, hits := operandRecord.lookupOrigins(name)
			if hits > 1 {
				a.readReference(source, loc, field, hits, nil, false)
				continue
			}
			if hits == 1 && !operandRecord.unknownWidth {
				origins.ids, origins.whole = field.ids, field.whole
				oid, record = field.typ, field.record
				continue
			}
			if operandRecord.unknownWidth {
				continue
			}
		}
		found := false
		for _, column := range a.cols[relation] {
			if name != column.Name {
				continue
			}
			// View capture already records this field dependency. The value
			// originates from the operand, which need not read the field's table.
			if !a.view {
				a.column("reads", column.ID, loc)
			}
			oid = a.s.ColumnTypes[column.ID]
			found = true
			break
		}
		if !found && (relation != "" || operandType == recordOID) && name != "" {
			method := []string{name}
			if ids := a.compositeCalls(method, operandType); len(ids) > 0 {
				at := -1
				if len(source) > 0 {
					at = loc
				}
				a.callEvidence(ids, method, source, at, false)
				origins.setMethod = origins.setMethod || a.nonScalarCall(ids)
				oid = a.callResult(ids, nil, operandType)
			}
		}
	}
	origins.typ = oid
	origins.record = record
	return origins.unique()
}

func indirectionStart(v any) int {
	for nested := child(v, "A_Indirection"); nested != nil; nested = child(v, "A_Indirection") {
		v = nested["arg"]
	}
	if column := child(v, "ColumnRef"); column != nil {
		return num(column, "location")
	}
	if param := child(v, "ParamRef"); param != nil {
		return num(param, "location")
	}
	return -1
}
