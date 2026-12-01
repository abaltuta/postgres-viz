package analysis

import (
	"fmt"
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestNamedWindowLineage(t *testing.T) {
	const sql = `SELECT
  row_number() OVER w AS named,
  row_number() OVER (w ORDER BY o.total) AS inline_inherited,
  row_number() OVER w_sorted AS named_inherited,
  row_number() OVER w_sorted AS repeated,
  (SELECT row_number() OVER w FROM customers c WINDOW w AS (ORDER BY c.id) LIMIT 1) AS nested,
  row_number() OVER framed AS named_frame,
  row_number() OVER w_other AS unrelated,
  1 AS constant
FROM orders o
WINDOW w AS (PARTITION BY o.customer_id),
       w_sorted AS (w ORDER BY o.id),
       framed AS (w_sorted ROWS BETWEEN (SELECT max(a.id) FROM audit a) PRECEDING AND CURRENT ROW),
       w_other AS (ORDER BY length(o."Display Name")),
       unused AS (ORDER BY (SELECT max(a_unused.note) FROM audit a_unused))`
	s := scopeCatalog()
	s.Objects = append(s.Objects, snapshot.Object{ID: "visible", Name: "visible", Schema: "public", Kind: "view"})
	s.Definitions = []snapshot.Definition{{OwnerID: "visible", SQL: sql}}
	for i, col := range []string{"named", "inline_inherited", "named_inherited", "repeated", "nested", "named_frame", "unrelated", "constant"} {
		s.Columns = append(s.Columns, snapshot.Column{ID: col, ObjectID: "visible", Name: col, Position: i + 1})
	}
	for _, target := range []string{"orders.total", "orders.id", "orders.customer_id", "orders.Display Name", "customers.id", "audit.id", "audit.note"} {
		s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|visible|" + target, Source: "visible", Target: target, Kind: "selects", Provenance: "catalog"})
	}
	if err := Analyze(t.Context(), s, nil); err != nil {
		t.Fatal(err)
	}
	var lineage []string
	for _, e := range s.Relationships {
		if !strings.HasPrefix(e.ID, "selects|visible|") {
			lineage = append(lineage, e.Source+" "+e.Target)
		}
	}
	slices.Sort(lineage)
	want := []string{
		"inline_inherited orders.customer_id", "inline_inherited orders.total", "named orders.customer_id",
		"named_frame audit.id", "named_frame orders.customer_id", "named_frame orders.id",
		"named_inherited orders.customer_id", "named_inherited orders.id", "nested customers.id",
		"repeated orders.customer_id", "repeated orders.id", "unrelated orders.Display Name",
	}
	if !slices.Equal(lineage, want) {
		t.Errorf("output lineage = %v, want %v", lineage, want)
	}
	var gotSites []string
	for _, e := range s.Evidence {
		if e.OwnerID == "visible" && e.Provenance == "parsed" {
			if e.Start == nil || e.End == nil {
				t.Errorf("missing source span: %+v", e)
				continue
			}
			gotSites = append(gotSites, fmt.Sprintf("%s %s", e.RelationshipID, sql[*e.Start:*e.End]))
		}
	}
	slices.Sort(gotSites)
	wantSites := []string{
		"selects|visible|audit.id a.id", "selects|visible|audit.note a_unused.note", "selects|visible|customers.id c.id",
		`selects|visible|orders.Display Name o."Display Name"`, "selects|visible|orders.customer_id o.customer_id",
		"selects|visible|orders.id o.id", "selects|visible|orders.total o.total",
	}
	if !slices.Equal(gotSites, wantSites) {
		t.Errorf("read evidence = %v, want %v", gotSites, wantSites)
	}
}
