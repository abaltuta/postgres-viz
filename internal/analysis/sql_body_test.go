package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestSQLBodyCatalogRelationKinds(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		deps, want []string
	}{
		{"write-only", "BEGIN ATOMIC UPDATE entries SET amount = 1 WHERE account = 2; END",
			[]string{"amount", "account"}, []string{"reads:account", "updates:amount"}},
		{"read-write", "BEGIN ATOMIC UPDATE public.entries SET amount = amount + 1; END",
			[]string{"amount"}, []string{"reads:amount", "updates:amount"}},
		{"delete", "BEGIN ATOMIC DELETE FROM entries WHERE account = 2; END",
			[]string{"account"}, []string{"deletes:entries", "reads:account"}},
		{"return", "RETURN (SELECT amount FROM entries WHERE account = 2)",
			[]string{"amount", "account"}, []string{"reads:account", "reads:amount"}},
		{"ambiguous-server-binding", "RETURN (SELECT amount FROM entries)",
			[]string{"amount", "other_amount"}, []string{"depends-on:amount", "depends-on:other_amount"}},
		{"visible twin", "BEGIN ATOMIC UPDATE entries SET amount=1; SELECT amount FROM other.entries; END",
			[]string{"amount", "other_amount"}, []string{"reads:other_amount", "updates:amount"}},
		{"excluded visible twin", "BEGIN ATOMIC UPDATE entries SET amount=1; SELECT amount FROM other.entries; END",
			[]string{"other_amount"}, []string{"reads:other_amount"}},
		{"unknown", "BEGIN ATOMIC LOCK TABLE public.entries; END",
			[]string{"entries"}, []string{"depends-on:entries"}},
		{"typed-parameter", "RETURN (p).amount",
			[]string{"amount", "other_amount"}, []string{"depends-on:other_amount", "reads:amount"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := snapshot.New("test", nil, nil)
			switch tc.name {
			case "visible twin":
				s.VisibleRelations = map[string]string{"entries": "entries"}
			case "excluded visible twin":
				s.VisibleRelations = map[string]string{}
			}
			s.Objects = []snapshot.Object{
				{ID: "entries", Schema: "public", Name: "entries", Kind: "table"},
				{ID: "other_entries", Schema: "other", Name: "entries", Kind: "table"},
				{ID: "fn", Schema: "other", Name: "body()", Kind: "function"},
			}
			s.Columns = []snapshot.Column{
				{ID: "amount", ObjectID: "entries", Name: "amount", Position: 1},
				{ID: "account", ObjectID: "entries", Name: "account", Position: 2},
				{ID: "other_amount", ObjectID: "other_entries", Name: "amount", Position: 1},
			}
			for _, id := range tc.deps {
				s.Relationships = append(s.Relationships, snapshot.Relationship{
					ID: "depends-on|fn|" + id, Kind: "depends-on", Source: "fn", Target: id, Provenance: "catalog",
				})
			}
			r := snapshot.Routine{ID: "fn", Schema: "other", Language: "sql", HasSQLBody: true,
				Args: "p public.entries", Definition: "CREATE FUNCTION other.body(p public.entries) RETURNS int LANGUAGE SQL " + tc.body}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				got = append(got, e.Kind+":"+e.Target)
				if e.Target != "entries" || e.Kind == "depends-on" {
					if e.Provenance != "catalog" {
						t.Errorf("catalog endpoint lost provenance: %+v", e)
					}
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("got %v, want %v", got, tc.want)
			}
		})
	}
}
