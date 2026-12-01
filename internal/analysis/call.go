package analysis

import (
	"maps"
	"slices"
	"strings"

	"postgres-viz/internal/snapshot"
)

func (a *analyzer) parsedCall(f node, kind string) string {
	if a.body != nil || a.wholeRowParent != "" {
		return "" // Already handled by the catalog call walk.
	}
	parts := names(f["funcname"])
	ids := a.functions[last(parts)]
	if len(ids) == 0 {
		return ""
	}
	args := items(f["args"])
	argNames := callArgumentNames(args)
	var candidates []string
	for _, id := range ids {
		if a.objs[id].Kind == kind && acceptsCall(a.signatures[id], argNames, f["func_variadic"] == true) {
			candidates = append(candidates, id)
		}
	}
	resolveTypes := a.view || a.r.HasSQLBody
	if resolveTypes {
		// The server resolved these calls already. Never attach a location to
		// an overload which is not a catalog dependency of this definition.
		ids = slices.DeleteFunc(candidates, func(id string) bool {
			if !a.hiddenRoutines[id] && !a.edges["calls|"+a.r.ID+"|"+id] {
				return true
			}
			if len(parts) > 1 {
				return a.objs[id].Schema != parts[len(parts)-2]
			}
			return a.s.VisibleRoutines != nil && !a.s.VisibleRoutines[id]
		})
	} else {
		ids = a.schemaMatches(candidates, parts)
		resolveTypes = (len(parts) > 1 || a.r.SearchPath != nil) &&
			slices.ContainsFunc(candidates, func(id string) bool { return a.hiddenRoutines[id] })
	}
	if resolveTypes && kind == "function" && len(ids) > 1 {
		ids = a.exactOverloads(ids, args)
	}
	edge := a.recordCall(parts, ids, "parsed")
	if edge != "" {
		label := strings.Join(parts, ".")
		loc := num(f, "location")
		pos := loc + a.delta
		left, right := pos, pos
		if a.offset >= 0 && loc >= 0 && pos >= 0 && pos < len(a.sql) {
			left, right = a.identifierSpan(pos, parts, true)
		}
		a.evidence(edge, loc, label, left, right)
	}
	if len(ids) == 1 && !a.hiddenRoutines[ids[0]] {
		return ids[0]
	}
	return ""
}

// An exact positional type match wins over candidates requiring coercion.
// Leave resolution conservative for defaults, variadics and unknown inputs.
func (a *analyzer) exactOverloads(ids []string, args []any) []string {
	types := make([]string, len(args))
	for i, arg := range args {
		switch {
		case child(arg, "A_Const", "ival") != nil:
			types[i] = a.s.CallTypes["int4"]["pg_catalog"]
		case child(arg, "A_Const", "boolval") != nil:
			types[i] = a.s.CallTypes["bool"]["pg_catalog"]
		case child(arg, "TypeCast") != nil:
			cast := child(arg, "TypeCast", "typeName")
			parts := names(cast["names"])
			if len(items(cast["arrayBounds"])) > 0 || len(parts) == 0 {
				return ids
			}
			bySchema := a.s.CallTypes[last(parts)]
			if len(parts) == 2 {
				types[i] = bySchema[parts[0]]
			} else if len(parts) == 1 && (a.view || a.r.HasSQLBody) {
				types[i] = a.s.VisibleCallTypes[parts[0]]
			} else if len(parts) == 1 && a.r.SearchPath == nil {
				// Without SET search_path only a unique builtin type is
				// independent of the order of the caller's schemas.
				if len(bySchema) == 1 {
					types[i] = bySchema["pg_catalog"]
				}
			} else if len(parts) == 1 {
				for _, schema := range a.lookupPath() {
					if schema == "$user" || schema == "pg_temp" {
						break
					}
					if oid := bySchema[schema]; oid != "" {
						types[i] = oid
						break
					}
				}
			}
		}
		if types[i] == "" {
			return ids
		}
	}
	sig := strings.Join(types, " ")
	var exact []string
	for _, id := range ids {
		params := a.signatures[id]
		if len(params) != len(args) || last(params).Variadic || a.inputTypes[id] == nil {
			return ids
		}
		if *a.inputTypes[id] == sig {
			exact = append(exact, id)
		}
	}
	if len(exact) > 0 {
		return exact
	}
	return ids
}

// SQL-standard bodies already have server-resolved call edges. Walk their
// body for call locations, including occurrences inside utility statements.
func (a *analyzer) catalogBodyCalls(v any) {
	switch n := v.(type) {
	case []any:
		for _, item := range n {
			a.catalogBodyCalls(item)
		}
	case map[string]any:
		if num(child(n, "MultiAssignRef"), "colno") > 1 {
			return
		}
		if f := child(n, "FuncCall"); f != nil {
			a.parsedCall(f, "function")
		}
		if stmt := child(n, "CallStmt"); stmt != nil {
			f := child(stmt, "funccall")
			a.parsedCall(f, "procedure")
			a.catalogBodyCalls(f["args"])
			return
		}
		for _, k := range slices.Sorted(maps.Keys(n)) {
			a.catalogBodyCalls(n[k])
		}
	}
}

func callArgumentNames(args []any) []string {
	names := make([]string, len(args))
	for i, arg := range args {
		names[i] = str(child(arg, "NamedArgExpr"), "name")
	}
	return names
}

func (w *plWalker) call(f node) {
	id := w.parsedCall(f, "procedure")
	args := items(f["args"])
	s := newScope(nil)
	params := w.signatures[id]
	slots := make([]int, len(args))
	if params == nil || !mapCallArguments(params, callArgumentNames(args), f["func_variadic"] == true, slots) {
		w.expr(args, s)
		return
	}
	for i, arg := range args {
		mode := params[slots[i]].Mode
		if named := child(arg, "NamedArgExpr"); named != nil {
			arg = named["arg"]
		}
		if mode == "o" || mode == "b" {
			if w.callOutputTarget(arg) && mode == "o" {
				continue
			}
		}
		w.expr(arg, s)
	}
}

func (w *plWalker) callOutputTarget(arg any) bool {
	if child(arg, "ParamRef") != nil {
		return true
	}
	if ref := child(arg, "ColumnRef"); ref != nil && !expandsStar(ref["fields"]) {
		return w.callVariableTarget(names(ref["fields"]))
	}
	// PostgreSQL requires a writable variable for each PL CALL output.
	return false
}

func (w *plWalker) callVariableTarget(parts []string) bool {
	if len(parts) == 0 || len(parts) > 3 {
		return false
	}
	key := variableName{name: parts[0]}
	fields := parts[1:]
	if len(parts) >= 2 {
		qualified := variableName{label: parts[0], name: parts[1]}
		if _, bound := w.variables[qualified]; bound {
			key, fields = qualified, parts[2:]
		}
	}
	if row := w.triggerRows[key]; row != "" {
		if len(fields) > 0 {
			w.triggerFieldWrite(fields[0])
		} else if row == "new" {
			w.triggerRowWrite()
		}
	}
	_, bound := w.variables[key]
	return bound
}

func acceptsCall(params []snapshot.CallParameter, names []string, explicitVariadic bool) bool {
	return mapCallArguments(params, names, explicitVariadic, nil)
}

func mapCallArguments(params []snapshot.CallParameter, names []string, explicitVariadic bool, slots []int) bool {
	if params == nil {
		return true // No signature metadata.
	}
	expand := last(params).Variadic && !explicitVariadic
	if len(names) > len(params) && !expand {
		return false
	}
	supplied := make([]bool, len(params))
	named := false
	for i, name := range names {
		slot := i
		if name != "" {
			// PostgreSQL only accepts named notation for variadic routines
			// when the caller explicitly passes the array.
			if expand {
				return false
			}
			named = true
			slot = slices.IndexFunc(params, func(p snapshot.CallParameter) bool { return p.Name == name })
			if slot < 0 || supplied[slot] || (params[slot].Variadic && i != len(names)-1) {
				return false
			}
		} else if named {
			return false
		}
		if slot < len(params) {
			supplied[slot] = true
		} else {
			slot = len(params) - 1
		}
		if slots != nil {
			slots[i] = slot
		}
	}
	for i, p := range params {
		if !supplied[i] && !p.Defaulted {
			return false
		}
	}
	return true
}
