package analysis

import "postgres-viz/internal/snapshot"

func (c *catalog) policyPredicate(p *parser, policy snapshot.Object, def snapshot.Definition) {
	tree, err := p.parse(def.SQL, false)
	if err != nil {
		return
	}
	a, s := c.ownerRowAnalyzer(p, policy)
	for _, stmt := range statements(tree) {
		create := child(stmt, "stmt", "CreatePolicyStmt")
		a.expr(create["qual"], s)
		a.expr(create["with_check"], s)
	}
}

func (c *catalog) ownerRowAnalyzer(p *parser, owner snapshot.Object) (analyzer, *scope) {
	a := analyzer{catalog: c, p: p, r: snapshot.Routine{ID: owner.ID}, wholeRowParent: owner.ParentID,
		whole: map[string]bool{}, uncertain: map[string]bool{}}
	parent := c.objs[owner.ParentID]
	row := a.base(parent.ID)
	s := newScope(nil)
	s.sources = []binding{row}
	s.names = []rangeName{{name: parent.Name, schema: parent.Schema, columns: row}}
	return a, s
}
