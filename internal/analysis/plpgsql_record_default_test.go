package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLRecordDefaults(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		want       []string
	}{
		{"call", `DECLARE copied record DEFAULT public.make_row(); BEGIN RETURN copied.id; END`, []string{"calls make_row parsed"}},
		{"select", `DECLARE copied record = (SELECT o FROM public.orders o WHERE o.id = 1); BEGIN RETURN copied.id; END`, []string{"reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"parser default", `DECLARE copied pg_catalog.record = (SELECT o FROM public.orders o WHERE o.id = 1); BEGIN RETURN copied.id; END`, []string{"reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"lexical bounds", `DECLARE ignored record := (SELECT ';' AS s); copied record DEFAULT /* ; */ (SELECT o FROM public.orders o WHERE $tag$; BEGIN END$tag$ <> '' AND o.id = 1); BEGIN RETURN copied.id; END`, []string{"reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"outer binding", `DECLARE copied public.orders; BEGIN DECLARE copied record := (SELECT copied); BEGIN RETURN copied.id; END; END`, []string{"reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"trigger copy", `DECLARE copied record := NEW; BEGIN copied.total := 777; RETURN copied; END`, []string{"modifies orders.total fallback", "reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"same name trigger copy", `DECLARE NEW record := NEW; BEGIN NEW.total := 777; RETURN NEW; END`, []string{"modifies orders.total fallback", "reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"shadowed source", `DECLARE NEW record := public.make_row(); copied record := NEW; BEGIN copied.total := 777; RETURN copied; END`, []string{"calls make_row parsed"}},
		{"later shadow", `DECLARE copied record := NEW; NEW record := public.make_row(); BEGIN copied.total := 777; RETURN copied; END`, []string{"calls make_row parsed", "modifies orders.total fallback", "reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
		{"overwrite", `DECLARE copied record := NEW; BEGIN copied.total := 777; SELECT 1 AS total INTO copied; RETURN copied; END`, []string{"reads orders.Display Name parsed", "reads orders.customer_id parsed", "reads orders.id parsed", "reads orders.total parsed"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "make_row", Name: "make_row", Kind: "function", Schema: "public"})
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Returns: "integer", Body: tc.body}
			switch tc.name {
			case "trigger copy", "same name trigger copy", "shadowed source", "later shadow", "overwrite":
				r.Returns = "trigger"
				s.Objects = append(s.Objects, snapshot.Object{ID: "trig", Kind: "trigger", ParentID: "orders"})
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "executes|trig|f", Kind: "executes", Source: "trig", Target: "f", Provenance: "catalog"})
			}
			r.Definition = "CREATE FUNCTION f() RETURNS " + r.Returns + " LANGUAGE plpgsql AS $$" + r.Body + "$$"
			if err := Analyze(t.Context(), s, []snapshot.Routine{r, {ID: "make_row", Name: "make_row", Schema: "public"}}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == r.ID {
					got = append(got, e.Kind+" "+e.Target+" "+e.Provenance)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("relationships = %v, want %v", got, tc.want)
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
		})
	}
}
