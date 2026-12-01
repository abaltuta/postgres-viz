package analysis

import (
	"context"
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLAndStatementBindings(t *testing.T) {
	for _, tc := range []struct {
		name, language, result, body string
		edges                        []string
		spans                        map[string]string // suffix starting at the expected reference
	}{
		{"nested", "plpgsql", "int", "#variable_conflict use_variable\nBEGIN DECLARE id int := 1; BEGIN PERFORM id + 1 FROM orders; END; PERFORM id + 2 FROM orders; RETURN 1; END",
			[]string{"reads orders.id"}, map[string]string{"id + 1": "", "id + 2": "orders.id"}},
		{"shadowed row", "plpgsql", "int", `DECLARE r customers; BEGIN IF true THEN DECLARE r orders := (SELECT o FROM orders o WHERE o.id = 1); BEGIN PERFORM r.total; END; ELSE DECLARE r audit; BEGIN PERFORM r.note; END; END IF; RETURN r.id; END`,
			[]string{"reads audit.note", "reads customers.id", "reads orders.Display Name", "reads orders.customer_id", "reads orders.id", "reads orders.total"}, map[string]string{"r.total;": "orders.total", "r.note;": "audit.note", "r.id;": "customers.id", "o.id =": "orders.id"}},
		{"case labels", "plpgsql", "int", `BEGIN CASE WHEN true THEN <<left_arm>> DECLARE r orders; BEGIN PERFORM r.total; END left_arm; ELSE <<"right ARM">> DECLARE r audit; BEGIN PERFORM r.note; END "right ARM"; END CASE; RETURN 1; END`,
			[]string{"reads audit.note", "reads orders.total"}, map[string]string{"r.total;": "orders.total", "r.note;": "audit.note"}},
		{"SQL case", "plpgsql", "int", `BEGIN PERFORM CASE WHEN true THEN begin ELSE 0 END FROM (VALUES (1)) AS q(begin); DECLARE r orders; BEGIN PERFORM r.total; END; RETURN 1; END`,
			[]string{"reads orders.total"}, map[string]string{"r.total;": "orders.total"}},
		{"trigger", "plpgsql", "trigger", `DECLARE _new record; "NEW" record; BEGIN _new := NEW; _new.note := 1; "NEW" := NEW; "NEW".note := 2; DECLARE new record; BEGIN new.note := 3; END; "new".id := 4; RETURN NEW; END`,
			[]string{"modifies audit.id", "reads audit.id", "reads audit.note"}, nil},
		{"returned copy", "plpgsql", "trigger", `DECLARE copied record; BEGIN copied := NEW; copied.note := 1; RETURN copied; END`, []string{"modifies audit.note", "reads audit.id", "reads audit.note"}, nil},
		{"reset copy", "plpgsql", "trigger", `DECLARE copied record; BEGIN copied := NEW; copied.note := 1; copied := OLD; copied.id := 2; RETURN copied; END`, []string{"modifies audit.id", "reads audit.id", "reads audit.note"}, nil},
		{"rowtypes", "plpgsql", "int", `DECLARE l orders%ROWTYPE; r customers%ROWTYPE; BEGIN l.total := 1; r.id := 2; RETURN l.total + r.id + (SELECT note FROM audit); END`,
			[]string{"reads audit.note", "reads customers.id", "reads orders.total"}, map[string]string{"l.total +": "orders.total", "r.id +": "customers.id", "note FROM": "audit.note"}},
		{"copy", "sql", "void", `COPY orders (total) TO STDOUT; COPY customers (name) FROM STDIN WHERE id > 0`,
			[]string{"inserts customers.name", "reads customers.id", "reads orders.total"}, map[string]string{"id >": "customers.id", "total) TO": "", "name) FROM": ""}},
		{"merge", "sql", "void", `MERGE INTO orders t USING customers s ON t.id=s.id WHEN NOT MATCHED BY TARGET AND id > 1 THEN INSERT(id) VALUES(id + 2) WHEN NOT MATCHED BY SOURCE AND id > 3 THEN UPDATE SET total=id + 4`,
			[]string{"inserts orders.id", "reads customers.id", "reads orders.id", "updates orders.total"}, map[string]string{"id > 1": "customers.id", "id + 2": "customers.id", "id > 3": "orders.id", "id + 4": "orders.id"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			if tc.result == "trigger" {
				s.Objects = append(s.Objects, snapshot.Object{ID: "trig", Kind: "trigger", ParentID: "audit"})
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "executes|trig|f", Kind: "executes", Source: "trig", Target: "f", Provenance: "catalog"})
			}
			def := "CREATE FUNCTION f() RETURNS " + tc.result + " LANGUAGE " + tc.language + " AS $$" + tc.body + "$$"
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: tc.language, Returns: tc.result, Body: tc.body, Definition: def}
			if err := Analyze(context.Background(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == "f" {
					got = append(got, e.Kind+" "+e.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.edges) {
				t.Errorf("edges %v, want %v", got, tc.edges)
			}
			for suffix, target := range tc.spans {
				start := strings.Index(def, suffix)
				var targets []string
				for _, e := range s.Evidence {
					if e.Start != nil && *e.Start == start {
						targets = append(targets, e.RelationshipID)
					}
				}
				var want []string
				if target != "" {
					want = []string{"reads|f|" + target}
				}
				if !slices.Equal(targets, want) {
					t.Errorf("%q: evidence %v, want %v", suffix, targets, want)
				}
			}
			if len(s.Diagnostics.Warnings) > 0 || len(s.Diagnostics.Unresolved) > 0 {
				t.Errorf("diagnostics %+v", s.Diagnostics)
			}
		})
	}
}

func TestRecoveredRowtypeRejectsLaterUnknownField(t *testing.T) {
	for _, body := range []string{
		`DECLARE "r.dot" orders%ROWTYPE; BEGIN "r.dot"."missing.field" := 1; RETURN 0; END`,
		`DECLARE l orders%ROWTYPE; r customers%ROWTYPE; BEGIN l.id := 1; r.id := 2; l.missing := 3; RETURN 0; END`,
		`DECLARE r orders%ROWTYPE; BEGIN r.total := 1; DECLARE r audit%ROWTYPE; BEGIN r.note := 'x'; r.total := 1; END; RETURN 0; END`,
	} {
		r := snapshot.Routine{ID: "f", Schema: "public", Language: "plpgsql", Body: body, Definition: "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$" + body + "$$"}
		s := scopeCatalog()
		if err := Analyze(context.Background(), s, []snapshot.Routine{r}); err != nil {
			t.Fatal(err)
		}
		if !slices.Contains(s.Diagnostics.Warnings, "1 routines required fallback analysis") {
			t.Errorf("%s: diagnostics %+v", body, s.Diagnostics)
		}
	}
}
