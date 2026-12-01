package analysis

import (
	"maps"
	"regexp"
	"slices"
	"strings"

	"postgres-viz/internal/snapshot"
)

func (a *analyzer) parsedCall(f node, kind string) {
	if a.body != nil || a.policyParent != "" {
		return // Already handled by the catalog call walk.
	}
	parts := names(f["funcname"])
	ids := a.functions[last(parts)]
	if len(ids) == 0 {
		return
	}
	args := items(f["args"])
	argNames := make([]string, len(args))
	for i, arg := range args {
		argNames[i] = str(child(arg, "NamedArgExpr"), "name")
	}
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
		width := 0
		if loc >= 0 && pos >= 0 && pos < len(a.sql) {
			text := callText.FindString(a.sql[pos:])
			tokens := callIdentifier.FindAllString(text, -1)
			if len(tokens) == len(parts) && strings.HasPrefix(strings.TrimSpace(a.sql[pos+len(text):]), "(") {
				for i := range tokens {
					tokens[i] = folded(tokens[i])
				}
				if slices.Equal(tokens, parts) {
					width = len(text)
				}
			}
		}
		a.evidence(edge, loc, label, pos, pos+width)
	}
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

var callText = regexp.MustCompile(`^(?:` + ident + `|\*)(?:\s*\.\s*(?:` + ident + `|\*))*`)
var callIdentifier = regexp.MustCompile(ident)

// SQL-standard bodies already have server-resolved call edges. Walk their
// body for call locations, including occurrences inside utility statements.
func (a *analyzer) catalogBodyCalls(v any) {
	switch n := v.(type) {
	case []any:
		for _, item := range n {
			a.catalogBodyCalls(item)
		}
	case map[string]any:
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

func acceptsCall(params []snapshot.CallParameter, names []string, explicitVariadic bool) bool {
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
		}
	}
	for i, p := range params {
		if !supplied[i] && !p.Defaulted {
			return false
		}
	}
	return true
}
