package analysis

import (
	"strings"

	"postgres-viz/internal/snapshot"
)

func (c *catalog) indexExpression(p *parser, owner snapshot.Object, sql string) {
	// pg_get_indexdef prints whole-row variables as owner.*.
	if !strings.Contains(sql, ".*") {
		return
	}
	tree, err := p.parse(sql, false)
	if err != nil {
		return
	}
	a, s := c.ownerRowAnalyzer(p, owner)
	a.wholeRowScope = s // Index expressions have no nested query scope.
	for _, stmt := range statements(tree) {
		create := child(stmt, "stmt", "IndexStmt")
		for _, param := range items(create["indexParams"]) {
			a.expr(child(param, "IndexElem")["expr"], s)
		}
		a.expr(create["whereClause"], s)
	}
}
