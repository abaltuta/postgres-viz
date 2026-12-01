package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLCallOutputs(t *testing.T) {
	const readID = "reads orders.id parsed"
	const readTotal = "reads orders.total parsed"
	const writeCustomer = "modifies orders.customer_id fallback"
	const writeTotal = "modifies orders.total fallback"
	const call = "calls p parsed"
	for _, tc := range []struct {
		name, body string
		want       []string
		ambiguous  bool
	}{
		{"positional", `CALL public.p(NEW.id, NEW.customer_id, NEW.total);`, []string{call, writeCustomer, writeTotal, readID, readTotal}, false},
		{"named", `CALL public.p(accum => NEW.total, input => NEW.id, output => NEW.customer_id);`, []string{call, writeCustomer, writeTotal, readID, readTotal}, false},
		{"shadowed", `DECLARE NEW public.orders; BEGIN CALL public.p(NEW.id, NEW.customer_id, NEW.total); END;`, []string{call, readID, readTotal}, false},
		{"outer qualified", `<<inner>> DECLARE NEW public.orders; BEGIN CALL public.p(NEW.id, f.NEW.customer_id, NEW.total); END inner;`, []string{call, writeCustomer, readID, readTotal}, false},
		{"alias", `DECLARE output_row ALIAS FOR NEW; BEGIN CALL public.p(output_row.id, output_row.customer_id, output_row.total); END;`, []string{call, writeCustomer, writeTotal, readID, readTotal}, false},
		{"index read", `CALL public.p((ARRAY[1, 2])[NEW.id], NEW.customer_id, NEW.total);`, []string{call, writeCustomer, writeTotal, readID, readTotal}, false},
		{"overloaded", `CALL public.p(NEW.id, NEW.customer_id, NEW.total);`, []string{"reads orders.customer_id parsed", readID, readTotal}, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "trig", Kind: "trigger", ParentID: "orders"}, snapshot.Object{ID: "p", Kind: "procedure", Schema: "public"})
			s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "executes|trig|f", Kind: "executes", Source: "trig", Target: "f", Provenance: "catalog"})
			body := "BEGIN " + tc.body + " RETURN NEW; END"
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Returns: "trigger", Body: body,
				Definition: "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$" + body + "$$"}
			proc := snapshot.Routine{ID: "p", Name: "p", Schema: "public", CallParameters: []snapshot.CallParameter{
				{Name: "input", Mode: "i"}, {Name: "output", Mode: "o"}, {Name: "accum", Mode: "b"},
			}}
			routines := []snapshot.Routine{r, proc}
			if tc.ambiguous {
				proc.ID = "p2"
				s.Objects = append(s.Objects, snapshot.Object{ID: proc.ID, Kind: "procedure", Schema: "public"})
				routines = append(routines, proc)
			}
			if err := Analyze(t.Context(), s, routines); err != nil {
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
			if (len(s.Diagnostics.Unresolved) > 0) != tc.ambiguous || (len(s.Diagnostics.Warnings) > 0) != tc.ambiguous {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
		})
	}
}
