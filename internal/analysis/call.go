package analysis

import (
	"maps"
	"slices"
	"strconv"
	"strings"

	"postgres-viz/internal/snapshot"
)

func (a *analyzer) parsedCall(f node, kind string) string {
	if a.body != nil || a.wholeRowParent != "" {
		return "" // Already handled by the catalog call walk.
	}
	parts := names(f["funcname"])
	ids := a.callCandidates(f, kind)
	a.callEvidence(ids, parts, parts, num(f, "location"), true)
	if len(ids) == 1 && !a.hiddenRoutines[ids[0]] {
		return ids[0]
	}
	return ""
}

func (a *analyzer) callCandidates(f node, kind string) []string {
	if kind == "function" {
		if target, exact := a.typeOrExactCall(f, plainFunctionArgument(f), ""); target != "" || len(exact) > 0 {
			return exact
		}
	}
	return a.routineCandidates(f, kind)
}

func (a *analyzer) routineCandidates(f node, kind string) []string {
	parts := names(f["funcname"])
	overloads := a.functions[last(parts)]
	if len(overloads) == 0 {
		return nil
	}
	args := items(f["args"])
	argNames := callArgumentNames(args)
	var candidates []string
	for _, id := range overloads {
		if len(parts) > 1 && a.objs[id].Schema != parts[len(parts)-2] {
			continue
		}
		if a.objs[id].Kind == kind && acceptsCall(a.signatures[id], argNames, f["func_variadic"] == true) {
			candidates = append(candidates, id)
		}
	}
	ids := a.visibleCallCandidates(candidates, parts)
	if (a.view || a.r.HasSQLBody || len(parts) > 1 || a.r.SearchPath != nil) && kind == "function" && len(ids) > 1 {
		ids = a.exactOverloads(ids, args)
	}
	return ids
}

func plainFunctionArgument(f node) any {
	args := items(f["args"])
	if len(args) == 1 && child(args[0], "NamedArgExpr") == nil && f["over"] == nil && f["agg_order"] == nil &&
		f["agg_filter"] == nil && f["agg_star"] != true && f["agg_distinct"] != true &&
		f["agg_within_group"] != true && f["func_variadic"] != true {
		return args[0]
	}
	return nil
}

func (a *analyzer) typeOrExactCall(f node, arg any, oid string) (string, []string) {
	if arg == nil {
		return "", nil
	}
	parts := names(f["funcname"])
	target := a.functionCastType(parts)
	if !a.s.CallTypeInfo[target].CastTarget {
		return "", nil
	}
	if oid == "" {
		oid = a.rawCallArgumentType(arg)
	}
	if oid == "" {
		literal := child(arg, "A_Const")
		if literal["sval"] != nil || literal["isnull"] == true {
			return target, nil
		}
		return "", nil
	}
	// PostgreSQL checks an exact routine signature before trying a type name.
	exact := a.routineCandidates(f, "function")
	expanded := func(id string) bool {
		params := a.signatures[id]
		return len(params) == 1 && params[0].Variadic
	}
	exact = slices.DeleteFunc(exact, func(id string) bool {
		sig := a.inputTypes[id]
		if sig == nil {
			return true
		}
		input, _, _ := strings.Cut(*sig, " ")
		if expanded(id) {
			input = a.routineShapes[id].variadicType
		}
		return input != oid
	})
	if len(exact) > 0 {
		if len(parts) == 1 && !a.view && !a.r.HasSQLBody && a.r.SearchPath != nil {
			schema := a.objs[exact[0]].Schema
			exact = slices.DeleteFunc(exact, func(id string) bool { return a.objs[id].Schema != schema })
		}
		if !slices.ContainsFunc(exact, expanded) {
			return "", exact
		}
		ordinary := map[string]bool{}
		for _, id := range exact {
			if !expanded(id) {
				ordinary[a.objs[id].Schema] = true
			}
		}
		return "", slices.DeleteFunc(exact, func(id string) bool { return expanded(id) && ordinary[a.objs[id].Schema] })
	}
	source, base := a.baseType(oid), a.baseType(target)
	if source == base {
		return target, nil
	}
	sourceType, baseType := a.s.CallTypeInfo[source], a.s.CallTypeInfo[base]
	switch a.s.ExplicitCasts[[2]string{source, base}] {
	case "b": // Binary-compatible coercion.
		return target, nil
	case "f": // Cast implemented by a function.
		return "", nil
	case "":
		if !sourceType.StringType && !baseType.StringType {
			return "", nil
		}
	}
	// I/O coercion to a string type excludes composite and record inputs.
	if a.s.CallTypeInfo[target].StringType && (oid == recordOID || a.s.TypeShapes[source].Composite) {
		return "", nil
	}
	return target, nil
}

func (a *analyzer) functionCastType(parts []string) string {
	if len(parts) == 3 && parts[0] == a.s.Database {
		parts = parts[1:]
	}
	if len(parts) == 1 && !a.view && !a.r.HasSQLBody && a.r.SearchPath != nil {
		bySchema := a.s.CallTypes[parts[0]]
		for _, schema := range a.lookupPath() {
			if schema == "$user" {
				break
			}
			if schema != "pg_temp" && bySchema[schema] != "" {
				return bySchema[schema]
			}
		}
		return ""
	}
	return a.namedType(parts)
}

func (a *analyzer) rawCallArgumentType(arg any) string {
	if cast := child(arg, "TypeCast", "typeName"); cast != nil {
		return a.castType(cast)
	}
	literal := child(arg, "A_Const")
	switch {
	case literal["ival"] != nil:
		return "23" // integer
	case literal["boolval"] != nil:
		return "16" // boolean
	case literal["fval"] != nil:
		if _, err := strconv.ParseInt(str(child(literal, "fval"), "fval"), 10, 64); err == nil {
			return "20" // bigint
		}
		return "1700" // numeric
	}
	return ""
}

func (a *analyzer) callEvidence(ids, name, source []string, loc int, callSyntax bool) {
	if a.body != nil || a.wholeRowParent != "" || a.lineageOnly {
		return
	}
	edge := a.recordCall(name, ids, "parsed")
	if edge == "" {
		return
	}
	pos := loc + a.delta
	left, right := pos, pos
	if a.offset >= 0 && loc >= 0 && pos >= 0 && pos < len(a.sql) {
		left, right = a.identifierSpan(pos, source, callSyntax)
	}
	a.evidence(edge, loc, strings.Join(source, "."), left, right)
}

const anyElementOID = "2283"

func (a *analyzer) callResult(ids, names []string, actual ...string) string {
	if len(ids) != 1 || a.hiddenRoutines[ids[0]] {
		return ""
	}
	id := ids[0]
	shape := a.routineShapes[id]
	if shape.returnType != anyElementOID {
		return shape.returnType
	}
	signature := a.inputTypes[id]
	if signature == nil || shape.variadicType != "" {
		return ""
	}
	formals := strings.Fields(*signature)
	if len(formals) != len(actual) {
		return ""
	}
	var slots []int
	if slices.ContainsFunc(names, func(name string) bool { return name != "" }) {
		params := a.signatures[id]
		slots = make([]int, len(actual))
		if len(params) != len(formals) || !mapCallArguments(params, names, false, slots) {
			return ""
		}
	}
	var result string
	for i, oid := range actual {
		slot := i
		if slots != nil {
			slot = slots[i]
		}
		switch formals[slot] {
		case anyElementOID:
			// The simple polymorphic family preserves identical domain inputs.
			if oid == "" || oid == anyElementOID || (result != "" && result != oid) {
				return ""
			}
			result = oid
		case "2277", "2776", "3500", "3831", "4537": // anyarray, anynonarray, anyenum, anyrange, anymultirange
			return ""
		}
	}
	return result
}

func (a *analyzer) visibleCallCandidates(candidates, parts []string) []string {
	if a.view || a.r.HasSQLBody {
		// The server resolved these calls already. Never attach a location to
		// an overload which is not a catalog dependency of this definition.
		return slices.DeleteFunc(candidates, func(id string) bool {
			if !a.hiddenRoutines[id] && !a.edges["calls|"+a.r.ID+"|"+id] {
				return true
			}
			if len(parts) > 1 {
				return a.objs[id].Schema != parts[len(parts)-2]
			}
			return a.s.VisibleRoutines != nil && !a.s.VisibleRoutines[id]
		})
	}
	return a.schemaMatches(candidates, parts)
}

// An exact positional type match wins over candidates requiring coercion.
// Leave resolution conservative for defaults, variadics and unknown inputs.
func (a *analyzer) exactOverloads(ids []string, args []any) []string {
	types := make([]string, len(args))
	for i, arg := range args {
		types[i] = a.rawCallArgumentType(arg)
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

func (a *analyzer) castType(typ node) string {
	var scratch [3]string
	oid := a.namedType(collectNames(typ["names"], scratch[:0]))
	if len(items(typ["arrayBounds"])) > 0 {
		return a.s.TypeShapes[oid].Array
	}
	return oid
}

func (a *analyzer) namedType(parts []string) string {
	bySchema := a.s.CallTypes[last(parts)]
	switch len(parts) {
	case 2:
		return bySchema[parts[0]]
	case 1:
		if a.view || a.r.HasSQLBody {
			return a.s.VisibleCallTypes[parts[0]]
		}
		if a.r.SearchPath == nil {
			if len(bySchema) == 1 {
				return bySchema["pg_catalog"]
			}
			return ""
		}
		for _, schema := range a.lookupPath() {
			if schema == "$user" || schema == "pg_temp" {
				break
			}
			if oid := bySchema[schema]; oid != "" {
				return oid
			}
		}
	}
	return ""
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
