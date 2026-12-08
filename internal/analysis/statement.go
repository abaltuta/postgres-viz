package analysis

import (
	"slices"
	"strings"

	"postgres-viz/internal/snapshot"
)

func (a *analyzer) namedConflictKeys(rel, name string) {
	for _, e := range a.s.Relationships {
		if e.Kind != "constrains" && e.Kind != "reads" {
			continue
		}
		k := a.objs[e.Source]
		if k.Kind != "constraint" || k.ParentID != rel || k.Name != name {
			continue
		}
		if strings.HasPrefix(k.Detail, "EXCLUDE ") ||
			e.Kind == "constrains" && (strings.HasPrefix(k.Detail, "PRIMARY KEY ") || strings.HasPrefix(k.Detail, "UNIQUE ")) {
			a.column("reads", e.Target, -1)
		}
	}
}

func (a *analyzer) targets(list any, rel, kind string, target binding) {
	a.table(kind, rel)
	for _, v := range items(list) {
		t := child(v, "ResTarget")
		name := str(t, "name")
		ids, _ := target.lookup(name)
		for _, id := range ids {
			a.column(kind, id, num(t, "location"), name)
		}
	}
}

func (a *analyzer) insertTargets(list any, rel string, target, source binding) {
	if len(items(list)) > 0 {
		a.targets(list, rel, "inserts", target)
		return
	}
	columns := a.cols[rel]
	width := len(source.columns)
	if source.unknownWidth || width == 0 || width > len(columns) {
		// Keep this statement's table write even if another statement names columns.
		if !a.view {
			a.addEdge("inserts", rel, "parsed")
		}
		return
	}
	for _, col := range columns[:width] {
		a.column("inserts", col.ID, -1, col.Name)
	}
}

func (a *analyzer) statement(stmt node, parent *scope) binding {
	if q := child(stmt, "SelectStmt"); q != nil {
		return a.selectStmt(q, parent)
	}
	s := newScope(parent)
	for tag, data := range stmt {
		n := obj(data)
		rv := child(n, "relation")
		rel := a.sqlRelation(rv)
		a.with(child(n, "withClause"), s)
		target := a.relationBinding(rel)
		if target.systemCols {
			target.systemOwner = rel
		}
		name := str(child(rv, "alias"), "aliasname")
		var schema string
		if name == "" {
			name = str(rv, "relname")
			schema = a.objs[rel].Schema
		}
		bindTarget := func() {
			if name != "" {
				s.names = append(s.names, rangeName{name, schema, target})
				s.sources = append(s.sources, target)
			}
		}
		switch tag {
		case "InsertStmt":
			source := a.statement(child(n, "selectStmt"), s)
			a.insertTargets(n["cols"], rel, target, source)
			a.expr(n["cols"], s)
			bindTarget()
			if conflict := child(n, "onConflictClause"); conflict != nil {
				infer := child(conflict, "infer")
				if name := str(infer, "conname"); name != "" {
					a.namedConflictKeys(rel, name)
				}
				for _, elem := range items(infer["indexElems"]) {
					index := child(elem, "IndexElem")
					name := str(index, "name")
					ids, _ := target.lookup(name)
					loc := -1
					if index["location"] != nil {
						loc = num(index, "location")
					}
					for _, id := range ids {
						a.column("reads", id, loc, name)
					}
				}
				if len(items(conflict["targetList"])) > 0 {
					a.targets(conflict["targetList"], rel, "updates", target)
				}
				cs := newScope(s)
				excluded := target
				excluded.systemCols = false
				excluded.systemOwner = ""
				cs.names = append(cs.names, rangeName{name: "excluded", columns: excluded})
				a.expr(conflict["infer"], s)
				if str(conflict, "action") == "ONCONFLICT_SELECT" {
					a.table("reads", rel)
					cs.sources = []binding{target, excluded}
				}
				a.expr(conflict["targetList"], cs)
				a.expr(conflict["whereClause"], cs)
			}
		case "UpdateStmt", "DeleteStmt", "MergeStmt":
			bindTarget()
			for _, key := range []string{"fromClause", "usingClause"} {
				for _, f := range items(n[key]) {
					s.sources = append(s.sources, a.from(obj(f), s))
				}
			}
			switch tag {
			case "UpdateStmt":
				a.targets(n["targetList"], rel, "updates", target)
				a.expr(n["targetList"], s)
			case "DeleteStmt":
				a.table("deletes", rel)
			case "MergeStmt":
				targetNames, targetSources := len(s.names), len(s.sources)
				s.sources = append(s.sources, a.from(child(n, "sourceRelation"), s))
				a.expr(n["joinCondition"], s)
				for _, v := range items(n["mergeWhenClauses"]) {
					w := child(v, "MergeWhenClause")
					arm := *s
					switch str(w, "matchKind") {
					case "MERGE_WHEN_NOT_MATCHED_BY_SOURCE":
						arm.names, arm.sources = s.names[:targetNames], s.sources[:targetSources]
					case "MERGE_WHEN_NOT_MATCHED_BY_TARGET":
						arm.names, arm.sources = s.names[targetNames:], s.sources[targetSources:]
					}
					switch str(w, "commandType") {
					case "CMD_INSERT":
						if len(items(w["targetList"])) > 0 {
							a.targets(w["targetList"], rel, "inserts", target)
							break
						}
						a.expr(w["condition"], &arm)
						values := a.valuesRow(w["values"], &arm)
						a.insertTargets(nil, rel, target, values)
						continue
					case "CMD_UPDATE":
						a.targets(w["targetList"], rel, "updates", target)
					case "CMD_DELETE":
						a.table("deletes", rel)
					}
					a.expr(w, &arm)
				}
			}
			a.expr(n["whereClause"], s)
		case "RefreshMatViewStmt":
			a.table("writes", rel)
		case "CopyStmt":
			kind := "reads"
			if n["is_from"] == true {
				kind = "inserts"
			}
			a.table(kind, rel)
			for _, column := range names(n["attlist"]) {
				ids, _ := target.lookup(column)
				for _, id := range ids {
					a.column(kind, id, -1, column)
				}
			}
			bindTarget()
			a.expr(n["whereClause"], s)
			a.expr(n["query"], s)
		case "TruncateStmt":
			for _, v := range items(n["relations"]) {
				r := child(v, "RangeVar")
				a.table("deletes", a.sqlRelation(r))
			}
		case "CallStmt":
			f := child(n, "funccall")
			a.parsedCall(f, "procedure")
			a.expr(f["args"], s)
		default:
			a.expr(n, s)
		}
		if len(items(n["returningList"])) > 0 && supports(a.r.ServerVersion, 18) {
			aliases := child(n, "returningAliases")
			for _, role := range []string{"old", "new"} {
				if alias := str(aliases, role); alias != "" {
					s.names = append(s.names, rangeName{name: alias, columns: target})
				}
			}
			for _, role := range []string{"old", "new"} {
				if str(aliases, role) == "" && len(s.qualified("", role)) == 0 {
					s.names = append(s.names, rangeName{name: role, columns: target})
				}
			}
		}
		return a.outputs(n["returningList"], s)
	}
	return binding{}
}
func statements(tree any) []any { return items(obj(tree)["stmts"]) }
func (a *analyzer) query(tree any) {
	stmts := statements(tree)
	for _, v := range stmts {
		stmt := child(v, "stmt")
		out := a.statement(stmt, newScope(nil))
		if a.view && len(stmts) == 1 && child(stmt, "SelectStmt") != nil {
			a.viewOutputLineage(out)
		}
	}
}

func (a *analyzer) viewOutputLineage(out binding) {
	columns := a.cols[a.r.ID]
	if out.unknownWidth || len(out.columns) != len(columns) {
		return
	}
	for i, column := range columns {
		if column.Position != i+1 {
			return
		}
	}

	dependencies := a.viewDependencies[a.r.ID]
	owners := map[string]bool{}
	for target := range dependencies {
		if owner := a.parents[target]; owner != "" {
			owners[owner] = true
		} else {
			owners[target] = true
		}
	}
	for i, column := range columns {
		origins := out.columns[i].columnOrigins
		for _, target := range origins.ids {
			// A parsed view-wide reference is not catalog corroboration.
			owner := a.parents[target]
			corroborated := dependencies[target] || (owners[owner] && slices.Contains(origins.whole, target))
			if owner == "" || !corroborated || column.ID == target {
				continue
			}
			id := "selects|" + column.ID + "|" + target
			if !a.edges[id] {
				a.s.Relationships = append(a.s.Relationships, snapshot.Relationship{ID: id, Kind: "selects", Source: column.ID, Target: target, Provenance: "parsed"})
				a.edges[id] = true
			}
		}
	}
}
