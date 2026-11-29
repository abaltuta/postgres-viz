package analysis

import "postgres-viz/internal/snapshot"

// PostgreSQL records field dependencies for trigger predicates but consuming
// a whole trigger row does not create individual pg_depend column entries.
func (c *catalog) triggerPredicate(p *parser, trigger snapshot.Object, def snapshot.Definition) {
	tree, err := p.parse(def.SQL, false)
	if err != nil {
		return
	}
	for _, stmt := range statements(tree) {
		predicate := child(stmt, "stmt", "CreateTrigStmt")["whenClause"]
		if usesTriggerRow(predicate) {
			a := analyzer{catalog: c, r: snapshot.Routine{ID: trigger.ID}}
			for _, col := range c.cols[trigger.ParentID] {
				a.addEdge("reads", col.ID, "parsed")
			}
		}
	}
}

func triggerRowRef(v any) bool {
	fields := items(child(v, "ColumnRef")["fields"])
	if len(fields) != 1 && !(len(fields) == 2 && child(fields[1], "A_Star") != nil) {
		return false
	}
	row := str(child(fields[0], "String"), "sval")
	return row == "old" || row == "new"
}

func usesTriggerRow(v any) bool {
	if triggerRowRef(v) {
		return true
	}
	if ind := child(v, "A_Indirection"); ind != nil && triggerRowRef(ind["arg"]) {
		// (NEW).field projects a single field. Subscript expressions can
		// still independently consume a whole row.
		fields := items(ind["indirection"])
		if len(fields) > 0 && child(fields[0], "String") != nil {
			return usesTriggerRow(fields)
		}
	}
	switch n := v.(type) {
	case node:
		for _, value := range n {
			if usesTriggerRow(value) {
				return true
			}
		}
	case []any:
		for _, value := range n {
			if usesTriggerRow(value) {
				return true
			}
		}
	}
	return false
}
