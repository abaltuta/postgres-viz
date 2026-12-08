package analysis

import (
	"cmp"
	"maps"
	"slices"
	"strings"
)

const recordOID = "2249"

func (a *analyzer) relationBinding(id string) binding {
	b := a.base(id)
	b.rowType = a.s.RelationTypes[id]
	switch a.objs[id].Kind {
	case "table", "matview", "foreign":
		b.systemCols = true
	}
	return b
}

func (a *analyzer) compositeCalls(parts []string, oid string) []string {
	if oid == "" {
		return nil
	}
	base := a.baseType(oid)
	var candidates []string
	effective := map[string]string{}
	for _, id := range a.functions[last(parts)] {
		params := a.signatures[id]
		signature := a.inputTypes[id]
		if a.objs[id].Kind != "function" || signature == nil ||
			(params == nil && strings.Contains(*signature, " ")) ||
			!acceptsCall(params, []string{""}, false) {
			continue
		}
		input, _, _ := strings.Cut(*signature, " ")
		if len(params) == 1 && params[0].Variadic {
			input = a.routineShapes[id].variadicType
		}
		shape := a.typeShape(input)
		if input != oid && input != base && !compositeCoercion(input) &&
			!(oid == recordOID && (shape.Composite || shape.Relation != "")) &&
			!slices.Contains(a.s.InheritedRowTypes[base], input) && !slices.Contains(a.s.ImplicitRowCasts[base], a.baseType(input)) {
			continue
		}
		effective[id] = input
		candidates = append(candidates, id)
	}
	candidates = a.visibleCallCandidates(candidates, parts)
	// Identical effective signatures compete in the first matching schema.
	// Within a schema, a non-variadic overload wins over a variadic expansion.
	matches := map[string][]string{}
	for _, id := range candidates {
		input := effective[id]
		previous := matches[input]
		if len(previous) > 0 {
			schema := a.objs[id].Schema
			if len(parts) == 1 && !a.view && !a.r.HasSQLBody && a.r.SearchPath != nil && schema != a.objs[previous[0]].Schema {
				continue
			}
			expanded := func(id string) bool { return len(a.signatures[id]) == 1 && last(a.signatures[id]).Variadic }
			if expanded(id) && slices.ContainsFunc(previous, func(other string) bool {
				return a.objs[other].Schema == schema && !expanded(other)
			}) {
				continue
			}
			if !expanded(id) {
				previous = slices.DeleteFunc(previous, func(other string) bool { return a.objs[other].Schema == schema && expanded(other) })
			}
		}
		matches[input] = append(previous, id)
	}
	// PostgreSQL first checks exact matches, then counts matches using the
	// domain's base type. The compatible pseudo-types tie at that stage.
	for _, typ := range []string{oid, base} {
		if len(matches[typ]) > 0 {
			return matches[typ]
		}
	}
	var coercions []string
	for _, ids := range matches {
		coercions = append(coercions, ids...)
	}
	slices.Sort(coercions)
	return coercions
}

func compositeCoercion(oid string) bool {
	switch oid {
	case recordOID, "2276", anyElementOID, "2776", "5077", "5079": // any, anynonarray, anycompatible, anycompatiblenonarray
		return true
	}
	return false
}

// A whole-row range variable projects through the range's aliases. A
// composite value stored in an ordinary column uses its declared type.
func (a *analyzer) projectionRow(arg any, s *scope) (binding, bool) {
	cr := child(arg, "ColumnRef")
	parts := names(cr["fields"])
	switch {
	case expandsStar(cr["fields"]) && len(parts) >= 2 && len(parts) <= 3:
		matches := s.qualified(strings.Join(parts[:len(parts)-2], "."), parts[len(parts)-2])
		if len(matches) == 1 {
			return matches[0], true
		}
	case len(parts) == 1:
		name := parts[0]
		if _, hits := s.unqualified(name); hits != 0 {
			break
		}
		if _, bound := a.variables[variableName{name: name}]; bound && (a.conflict == "use_variable" || a.conflict == "error") {
			break
		}
		matches := s.qualified("", name)
		if len(matches) == 1 {
			return matches[0], true
		}
	}
	return binding{}, false
}

func (a *analyzer) projectionParameter(arg any, s *scope) (binding, bool) {
	if child(arg, "A_Indirection") != nil {
		return binding{}, false
	}
	cr := a.directColumn(arg, s)
	parts := names(cr["fields"])
	if len(parts) == 0 || len(parts) > 2 {
		return binding{}, false
	}
	key := variableName{name: last(parts)}
	if len(parts) == 2 {
		key.label = parts[0]
	}
	variable := a.variables[key]
	relation := a.typeShape(variable.typ).Relation
	if relation == "" {
		return binding{}, false
	}
	if cr["boundVariable"] != true {
		if len(parts) == 1 {
			_, hits := s.unqualified(key.name)
			if (hits != 0 && a.conflict != "use_variable") ||
				(a.conflict == "error" && len(s.qualified("", key.name)) > 0) {
				return binding{}, false
			}
		} else {
			for _, b := range s.qualified("", key.label) {
				if _, hits := b.lookupReference(key.name); hits != 0 && a.conflict != "use_variable" {
					return binding{}, false
				}
			}
		}
	}
	row := a.base(relation)
	row.rowType = variable.typ
	return row, true
}

func (a *analyzer) functionExpr(f node, s *scope) columnOrigins {
	args := items(f["args"])
	if arg := plainFunctionArgument(f); arg != nil {
		return a.singleArgumentCall(f, arg, s)
	}
	ids := a.callCandidates(f, "function")
	parts := names(f["funcname"])
	a.callEvidence(ids, parts, parts, num(f, "location"), true)
	var origins columnOrigins
	types := make([]string, len(args))
	for _, key := range slices.Sorted(maps.Keys(f)) {
		if key != "args" {
			origins.append(a.expr(f[key], s))
			continue
		}
		for i, arg := range args {
			if named := child(arg, "NamedArgExpr"); named != nil {
				arg = named["arg"]
			}
			resolved := a.expr(arg, s)
			types[i] = resolved.typ
			origins.append(resolved)
		}
	}
	over := child(f, "over")
	name := str(over, "name")
	if name == "" {
		name = str(over, "refname")
	}
	origins.append(s.windows[name])
	origins.typ = a.callResult(ids, callArgumentNames(args), types...)
	return origins.unique()
}

func (a *analyzer) singleArgumentCall(f node, arg any, s *scope) columnOrigins {
	parts := names(f["funcname"])
	loc := num(f, "location")
	row, whole := a.projectionRow(arg, s)
	var parameter bool
	if !whole {
		row, parameter = a.projectionParameter(arg, s)
	}
	var origins columnOrigins
	if !whole && !parameter {
		origins = a.expr(arg, s)
		if origins.record != nil {
			row = *origins.record
		} else if shape := a.typeShape(origins.typ); shape.Relation != "" {
			row = a.base(shape.Relation)
			row.rowType = origins.typ
		} else if shape.Composite || origins.typ == recordOID {
			row.rowType = origins.typ
		}
	}
	target, ids := a.typeOrExactCall(f, arg, cmp.Or(origins.typ, row.rowType))
	if target != "" {
		if whole || parameter {
			origins = a.expr(arg, s)
		}
		origins.typ, origins.record = target, nil
		return origins
	}
	if len(ids) == 0 {
		ids = a.compositeCalls(parts, row.rowType)
	}
	if len(ids) == 0 {
		if len(parts) == 1 {
			field, hits := row.lookupReference(parts[0])
			if hits > 0 {
				if !a.readReference(parts, loc, field, hits, nil, parameter && a.body != nil && a.r.ArgRelations != nil) {
					return columnOrigins{}
				}
				if whole || parameter || (origins.record != nil && !row.unknownWidth) {
					field.nullable = uniqueOrigins(slices.Concat(field.nullable, origins.nullable))
					field.systemOwner = ""
					return field
				}
				origins.typ, origins.record = field.typ, field.record
				return origins
			}
		}
		ids = a.routineCandidates(f, "function")
	}
	a.callEvidence(ids, parts, parts, loc, true)
	if whole || parameter {
		origins = a.expr(arg, s)
	}
	origins.typ = a.callResult(ids, nil, origins.typ)
	origins.record = nil
	return origins
}
