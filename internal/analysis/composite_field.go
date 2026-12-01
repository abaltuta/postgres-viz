package analysis

import "postgres-viz/internal/snapshot"

func (a *analyzer) typeShape(oid string) snapshot.TypeShape {
	shape := a.s.TypeShapes[oid]
	for shape.Base != "" {
		shape = a.s.TypeShapes[shape.Base]
	}
	return shape
}

func (a *analyzer) indirectField(ind node, s *scope) columnOrigins {
	origins := a.expr(ind["arg"], s)
	oid := origins.typ
	steps := items(ind["indirection"])
	for len(steps) > 0 {
		if child(steps[0], "A_Indices") != nil {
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
		relation := a.typeShape(oid).Relation
		oid = ""
		for _, column := range a.cols[relation] {
			if name != column.Name {
				continue
			}
			// View capture already records this field dependency. The value
			// originates from the operand, which need not read the field's table.
			if !a.view {
				a.column("reads", column.ID, indirectionStart(ind["arg"]))
			}
			oid = a.s.ColumnTypes[column.ID]
			break
		}
	}
	origins.typ = oid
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
