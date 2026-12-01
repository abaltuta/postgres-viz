package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestIndexWholeRowScope(t *testing.T) {
	for _, tc := range []struct {
		name, expr string
		want       []string
	}{
		{"whole owner", "hash_record(public.orders.*)", []string{"orders.Display Name", "orders.customer_id", "orders.id", "orders.star", "orders.total"}},
		{"quoted star column", `length(orders."*") + length('orders.*')`, nil},
		{"nested shadow", "length((SELECT row_to_json(orders.*)::text FROM customers AS orders))", nil},
		{"nested owner alias", "length((SELECT row_to_json(orders.*)::text FROM orders))", nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Columns = append(s.Columns, snapshot.Column{ID: "orders.star", Name: "*", ObjectID: "orders", Position: 5})
			s.Objects = append(s.Objects, snapshot.Object{ID: "idx", Name: "idx", Schema: "public", Kind: "index", ParentID: "orders"})
			s.Definitions = []snapshot.Definition{{OwnerID: "idx", SQL: "CREATE INDEX idx ON public.orders ((" + tc.expr + "))"}}
			if err := Analyze(t.Context(), s, nil); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, edge := range s.Relationships {
				if edge.Source == "idx" && edge.Kind == "reads" {
					got = append(got, edge.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("reads %v, want %v", got, tc.want)
			}
		})
	}
}
