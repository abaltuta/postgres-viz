package analysis

import "postgres-viz/internal/snapshot"

type sqlBodyDependencies struct {
	targets    map[string]string
	relations  map[string]bool
	classified map[string]bool
}

func sqlBodyEdges(edges []snapshot.Relationship) map[string][]snapshot.Relationship {
	byOwner := map[string][]snapshot.Relationship{}
	for _, edge := range edges {
		if edge.Kind == "depends-on" && edge.Provenance == "catalog" {
			byOwner[edge.Source] = append(byOwner[edge.Source], edge)
		}
	}
	return byOwner
}

func (a *analyzer) analyzeSQLBody(edges []snapshot.Relationship, classified map[string]bool) {
	if len(edges) == 0 && !a.catalogCalls[a.r.ID] {
		return
	}
	tree, err := a.p.parse(a.r.Definition, false)
	if err != nil {
		return
	}
	a.source(a.r.Definition, 0, true)
	for _, stmt := range statements(tree) {
		function := child(stmt, "stmt", "CreateFunctionStmt")
		a.bindParameters(function)
		body := function["sql_body"]
		a.catalogBodyCalls(body)
		if len(edges) == 0 {
			continue
		}
		a.body = &sqlBodyDependencies{targets: map[string]string{}, relations: map[string]bool{}, classified: classified}
		for _, edge := range edges {
			a.body.targets[edge.Target] = edge.ID
			relation := edge.Target
			if parent := a.parents[relation]; parent != "" {
				relation = parent
			}
			a.body.relations[relation] = true
		}
		if list := child(body, "List"); list != nil {
			for _, block := range items(list["items"]) {
				for _, statement := range items(child(block, "List")["items"]) {
					a.statement(obj(statement), nil)
				}
			}
		} else {
			a.statement(obj(body), nil)
		}
		a.finish()
		a.body = nil
	}
}

func (a *analyzer) sqlBodyRelation(name, schema string) string {
	if schema == "" && a.s.VisibleRelations != nil {
		id := a.s.VisibleRelations[name]
		if a.body.relations[id] {
			return id
		}
		return ""
	}
	var matched string
	for _, id := range a.relations[name] {
		if !a.body.relations[id] || (schema != "" && a.objs[id].Schema != schema) {
			continue
		}
		if matched != "" {
			return ""
		}
		matched = id
	}
	return matched
}

func (d *sqlBodyDependencies) relationOrigin(target, origin string) string {
	if origin != "parsed" {
		return ""
	}
	if edge := d.targets[target]; edge != "" {
		d.classified[edge] = true
		return "catalog"
	}
	if d.relations[target] {
		// Catalog capture keeps the more specific column dependency. The same
		// relation can still have a separate table-wide operation such as DELETE.
		return origin
	}
	return ""
}
