package analysis

import "slices"

func (a *analyzer) queryAggregate(v any, s *scope) bool {
	switch n := v.(type) {
	case []any:
		return slices.ContainsFunc(n, func(item any) bool { return a.queryAggregate(item, s) })
	case map[string]any:
		if n["SelectStmt"] != nil {
			return false
		}
		if f := child(n, "FuncCall"); f != nil && a.aggregateFunction(f) && localAggregate(f, s) {
			return true
		}
		for _, kind := range []string{"JsonObjectAgg", "JsonArrayAgg"} {
			if agg := child(n, kind); agg != nil && child(agg, "constructor", "over") == nil && localAggregate(agg, s) {
				return true
			}
		}
		for _, value := range n {
			if a.queryAggregate(value, s) {
				return true
			}
		}
	}
	return false
}

// An aggregate with only outer references belongs to the nearest referenced
// query, while constants and any local reference anchor it to this query.
func localAggregate(agg node, s *scope) bool {
	if s.parent == nil {
		return true
	}
	var local, outer bool
	var visit func(any)
	visit = func(v any) {
		switch n := v.(type) {
		case []any:
			for _, item := range n {
				visit(item)
			}
		case map[string]any:
			if n["SelectStmt"] != nil {
				// A subquery can contain references outside this query too.
				outer = true
				return
			}
			if ref := child(n, "ColumnRef"); ref != nil {
				if localAggregateColumn(names(ref["fields"]), s) {
					local = true
				} else {
					outer = true
				}
				return
			}
			for _, value := range n {
				visit(value)
			}
		}
	}
	visit(agg)
	return local || !outer
}

func localAggregateColumn(parts []string, s *scope) bool {
	current := *s
	current.parent = nil
	if len(parts) == 1 {
		name := parts[0]
		if _, hits := s.local(name); hits > 0 {
			return true
		}
		if _, hits := s.parent.unqualified(name); hits > 0 {
			return false
		}
		return len(current.qualified("", name)) > 0
	}
	if len(parts) >= 2 {
		schema := ""
		if len(parts) >= 3 {
			schema = parts[len(parts)-3]
		}
		return len(current.qualified(schema, parts[len(parts)-2])) > 0
	}
	return false
}
