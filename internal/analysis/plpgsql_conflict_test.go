package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLVariableConflictPrecedence(t *testing.T) {
	for _, tc := range []struct {
		name, setting, directive, want string
	}{
		{"default", "", "", "orders fallback"},
		{"explicit error", "error", "", "orders fallback"},
		{"configured column", "USE_COLUMN", "", "orders.total parsed"},
		{"configured variable", "use_variable", "", "orders parsed"},
		{"inline column", "use_variable", "use_column", "orders.total parsed"},
		{"inline error", "use_column", "error", "orders fallback"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			body := "DECLARE total numeric := 41; BEGIN RETURN (SELECT total FROM orders); END;"
			if tc.directive != "" {
				body = "#variable_conflict " + tc.directive + "\n" + body
			}
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: body, VariableConflict: tc.setting,
				Definition: "CREATE FUNCTION f() RETURNS numeric LANGUAGE plpgsql AS $$" + body + "$$"}
			s := scopeCatalog()
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var reads []string
			for _, e := range s.Relationships {
				if e.Kind == "reads" {
					reads = append(reads, e.Target+" "+e.Provenance)
				}
			}
			if !slices.Equal(reads, []string{tc.want}) {
				t.Errorf("reads = %v, want %s", reads, tc.want)
			}
			var diagnostics []string
			for _, d := range s.Diagnostics.Unresolved {
				diagnostics = append(diagnostics, d.Reason+" "+d.Identifier)
			}
			var want []string
			if tc.want == "orders fallback" {
				want = []string{"ambiguous total"}
			}
			if !slices.Equal(diagnostics, want) {
				t.Errorf("diagnostics = %v, want %v", diagnostics, want)
			}
		})
	}
}
