package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestRoutineCompositeBindings(t *testing.T) {
	for _, tc := range []struct {
		name, body, args string
		parents, edges   []string
		spans            map[string]string
	}{
		{"shadow", "BEGIN DECLARE new record; BEGIN SELECT 1 AS v INTO new; PERFORM new.v; END; PERFORM new.note; RETURN NEW; END", "", []string{"audit"}, []string{"reads audit.note"}, nil},
		{"trigger row", "BEGIN PERFORM row_to_json(NEW); RETURN NEW; END", "", []string{"audit"}, []string{"reads audit.id", "reads audit.note", "reads audit.v"}, nil},
		{"trigger notice", "BEGIN RAISE NOTICE '%', NEW; RETURN NEW; END", "", []string{"audit"}, []string{"reads audit.id", "reads audit.note", "reads audit.v"}, nil},
		{"return row", "BEGIN RETURN NEW; END", "", []string{"audit"}, nil, nil},
		{"typed row", "BEGIN PERFORM row_to_json(p); END", "p public.audit", nil, []string{"reads audit.id", "reads audit.note", "reads audit.v"}, nil},
		{"positional row", "BEGIN PERFORM row_to_json($1); END", "p public.audit", nil, []string{"reads audit.id", "reads audit.note", "reads audit.v"}, nil},
		{"qualified row", "BEGIN PERFORM row_to_json(f.p); END", "p public.audit", nil, []string{"reads audit.id", "reads audit.note", "reads audit.v"}, nil},
		{"typed field", "BEGIN PERFORM p.note; END", "p public.audit", nil, []string{"reads audit.note"}, nil},
		{"iterator", "#variable_conflict use_variable\nBEGIN FOR id IN 1..2 LOOP PERFORM id + 1 FROM orders; END LOOP; PERFORM id + 2 FROM orders; END", "", nil, []string{"reads orders.id"}, map[string]string{"id + 1": "", "id + 2": "orders.id"}},
		{"iterator shadows row", "#variable_conflict use_variable\nDECLARE id audit; BEGIN FOR id IN 1..2 LOOP PERFORM id + 1 FROM orders; END LOOP; PERFORM id.note; END", "", nil, []string{"reads audit.note", "reads orders"}, nil},
		{"handler", "#variable_conflict use_variable\nBEGIN BEGIN PERFORM sqlstate AS protected FROM audit; EXCEPTION WHEN others THEN PERFORM sqlstate AS handler, sqlerrm FROM audit; END; PERFORM sqlerrm AS outside FROM audit; END", "", nil, []string{"reads audit.sqlerrm", "reads audit.sqlstate"}, map[string]string{"sqlstate AS protected": "audit.sqlstate", "sqlstate AS handler": "", "sqlerrm AS outside": "audit.sqlerrm"}},
		{"bound cursor", "#variable_conflict use_variable\nDECLARE c CURSOR FOR SELECT 1 AS v; BEGIN FOR id IN c LOOP PERFORM id AS inside FROM orders; END LOOP; PERFORM id AS outside FROM orders; END", "", nil, []string{"reads orders.id"}, map[string]string{"id AS inside": "", "id AS outside": "orders.id"}},
		{"cursor argument", "#variable_conflict use_variable\nDECLARE c CURSOR(id int) FOR SELECT id AS inside FROM orders; BEGIN OPEN c(1); PERFORM id AS outside FROM orders; END", "", nil, []string{"reads orders.id"}, map[string]string{"id AS inside": "", "id AS outside": "orders.id"}},
		{"cursor shadows outer record", `DECLARE id audit; c CURSOR(id int) FOR SELECT id; BEGIN FOR id IN c(id.v) LOOP PERFORM id; END LOOP; PERFORM id.note; END`, "", nil, []string{"reads audit.note", "reads audit.v"}, nil},
		{"handler shadows outer record", `DECLARE sqlstate audit; BEGIN BEGIN PERFORM sqlstate.v; EXCEPTION WHEN others THEN PERFORM sqlstate; END; PERFORM sqlstate.note; END`, "", nil, []string{"reads audit.note", "reads audit.v"}, nil},
		{"dotted variable", `DECLARE "r.dot" audit%ROWTYPE; BEGIN "r.dot".v := 1; PERFORM "r.dot".v; END`, "", nil, []string{"reads audit.v"}, nil},
		{"dotted field", `DECLARE r audit%ROWTYPE; BEGIN r."v.dot" := 1; PERFORM r."v.dot"; END`, "", nil, []string{"reads audit.v.dot"}, nil},
		{"dotted variable and field", `DECLARE r orders%ROWTYPE; "r.dot" audit%ROWTYPE; BEGIN "r.dot"."v.dot" := 1; PERFORM "r.dot"."v.dot"; END`, "", nil, []string{"reads audit.v.dot"}, nil},
		{"dotted ambiguous split", `DECLARE r orders%ROWTYPE; "r.dot" audit%ROWTYPE; BEGIN r."dot.v.dot" := 1; "r.dot"."v.dot" := 2; PERFORM r."dot.v.dot", "r.dot"."v.dot"; END`, "", nil, []string{"reads audit.v.dot", "reads orders.dot.v.dot"}, nil},
		{"block label", "<<blk>> DECLARE r public.audit; BEGIN DECLARE r public.orders; BEGIN PERFORM r.total; PERFORM blk.r.note; END; END", "", nil, []string{"reads audit.note", "reads orders.total"}, map[string]string{"blk.r.note": "audit.note"}},
		{"function label", "BEGIN DECLARE p public.orders; BEGIN PERFORM f.p.note; END; END", "p public.audit", nil, []string{"reads audit.note"}, nil},
		{"rowtype", "BEGIN DECLARE r audit%ROWTYPE; BEGIN r.note := 'x'; INSERT INTO customers(name) VALUES(r.note); END; PERFORM id FROM audit; END", "", nil, []string{"inserts customers.name", "reads audit.id", "reads audit.note"}, map[string]string{"r.note);": "audit.note"}},
		{"reused rowtype", "DECLARE r orders%ROWTYPE; BEGIN r.total := 1; DECLARE r audit%ROWTYPE; BEGIN r.note := 'x'; PERFORM r.note; END; PERFORM r.total; END", "", nil, []string{"reads audit.note", "reads orders.total"}, nil},
		{"single trigger", "BEGIN INSERT INTO orders SELECT NEW.*; RETURN NEW; END", "", []string{"customers"}, []string{"inserts orders.id", "inserts orders.total", "reads customers.id", "reads customers.name"}, nil},
		{"double trigger", "BEGIN INSERT INTO orders SELECT NEW.*; RETURN NEW; END", "", []string{"customers", "customers"}, []string{"inserts orders.id", "inserts orders.total", "reads customers.id", "reads customers.name"}, nil},
		{"distinct triggers", "BEGIN INSERT INTO orders SELECT NEW.*; RETURN NEW; END", "", []string{"customers", "audit"}, []string{"inserts orders", "reads audit.id", "reads audit.note", "reads audit.v", "reads customers.id", "reads customers.name"}, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Columns = append(s.Columns, snapshot.Column{ID: "audit.v", ObjectID: "audit", Name: "v", Position: 3})
			if tc.name == "handler" || strings.HasPrefix(tc.name, "dotted") {
				for i, name := range []string{"v.dot", "sqlerrm", "sqlstate"} {
					s.Columns = append(s.Columns, snapshot.Column{ID: "audit." + name, ObjectID: "audit", Name: name, Position: 4 + i})
				}
			}
			if tc.name == "dotted ambiguous split" {
				s.Columns = append(s.Columns, snapshot.Column{ID: "orders.dot.v.dot", ObjectID: "orders", Name: "dot.v.dot", Position: 5})
			}
			result := "void"
			for i, parent := range tc.parents {
				id := []string{"t1", "t2"}[i]
				result = "trigger"
				s.Objects = append(s.Objects, snapshot.Object{ID: id, Kind: "trigger", ParentID: parent})
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "executes|" + id + "|f", Kind: "executes", Source: id, Target: "f", Provenance: "catalog"})
			}
			def := "CREATE FUNCTION f(" + tc.args + ") RETURNS " + result + " LANGUAGE plpgsql AS $$" + tc.body + "$$"
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Args: tc.args, Language: "plpgsql", Returns: result, Definition: def, Body: tc.body}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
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
				t.Errorf("edges %v want %v", got, tc.edges)
			}
			for suffix, target := range tc.spans {
				start := strings.Index(def, suffix)
				var found string
				for _, e := range s.Evidence {
					if e.Start != nil && *e.Start == start {
						found = strings.TrimPrefix(e.RelationshipID, "reads|f|")
					}
				}
				if found != target {
					t.Errorf("at %q got %q want %q", suffix, found, target)
				}
			}
			if len(s.Diagnostics.Warnings)+len(s.Diagnostics.Unresolved) > 0 {
				t.Errorf("diagnostics %+v", s.Diagnostics)
			}
		})
	}
}
