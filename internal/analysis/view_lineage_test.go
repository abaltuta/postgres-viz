package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestViewOutputLineage(t *testing.T) {
	for _, tc := range []struct {
		name, sql string
		positions []int
		want      []string
	}{
		{"renamed and reordered", `SELECT o.total + o.id AS amount, o.id AS key FROM orders o WHERE o.customer_id > 0`, []int{1, 2}, []string{"output1 orders.id", "output1 orders.total", "output2 orders.id"}},
		{"set branches", `SELECT o.total FROM orders o UNION ALL SELECT o.id FROM orders o`, []int{1}, []string{"output1 orders.id", "output1 orders.total"}},
		{"known star", `SELECT q.* FROM (SELECT o.total, o.id FROM orders o) q`, []int{1, 2}, []string{"output1 orders.total", "output2 orders.id"}},
		{"unknown star", `SELECT (ROW(o.total, o.id)).*, o.id FROM orders o`, []int{1, 2}, nil},
		{"width mismatch", `SELECT o.total FROM orders o`, []int{1, 2}, nil},
		{"position gap", `SELECT o.total, o.id FROM orders o`, []int{1, 3}, nil},
		{"uncorroborated column", `SELECT o."Display Name" FROM orders o`, []int{1}, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "visible", Name: "visible", Schema: "public", Kind: "view"})
			for i := len(tc.positions) - 1; i >= 0; i-- {
				name := []string{"output1", "output2"}[i]
				s.Columns = append(s.Columns, snapshot.Column{ID: name, ObjectID: "visible", Name: name, Position: tc.positions[i]})
			}
			s.Definitions = []snapshot.Definition{{OwnerID: "visible", SQL: tc.sql}}
			for _, target := range []string{"orders.total", "orders.id", "orders.customer_id"} {
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|visible|" + target, Source: "visible", Target: target, Kind: "selects", Provenance: "catalog"})
			}
			if err := Analyze(t.Context(), s, nil); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == "output1" || e.Source == "output2" {
					if e.Kind != "selects" || e.Provenance != "parsed" {
						t.Errorf("unexpected output relationship: %+v", e)
					}
					got = append(got, e.Source+" "+e.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("output lineage = %v, want %v", got, tc.want)
			}
		})
	}
}
