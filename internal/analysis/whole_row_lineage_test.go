package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestViewWholeRowLineage(t *testing.T) {
	orderCols := []string{"orders.Display Name", "orders.customer_id", "orders.id", "orders.total"}
	for _, tc := range []struct {
		name, sql string
		deps      []string
		want      [][]string
	}{
		{"qualified whole row", "SELECT to_jsonb(o.*) FROM orders o", []string{"orders"}, [][]string{orderCols}},
		{"bare whole row", "SELECT to_jsonb(o) FROM orders o", []string{"orders"}, [][]string{orderCols}},
		{"schema-qualified whole row", "SELECT to_jsonb(public.orders.*) FROM public.orders", []string{"orders"}, [][]string{orderCols}},
		{"mixed output", "SELECT to_jsonb(o.*), o.id, o.total FROM orders o", []string{"orders.id"}, [][]string{orderCols, {"orders.id"}, nil}},
		{"mixed owners", "SELECT jsonb_build_array(o, c.name) FROM orders o, customers c", []string{"orders.id", "customers.id"}, [][]string{orderCols}},
		{"unconfirmed owner", "SELECT to_jsonb(o.*) FROM orders o", []string{"customers.id"}, [][]string{nil}},
		{"CTE", "WITH c(doc, amount) AS (SELECT to_jsonb(o.*), o.total FROM orders o) SELECT doc, amount FROM c", []string{"orders.id"}, [][]string{orderCols, nil}},
		{"derived whole row does not upgrade scalar input", "SELECT to_jsonb(q.*) FROM (SELECT o.total FROM orders o) q", []string{"orders.id"}, [][]string{nil}},
		{"row constructor expands qualified star", "SELECT to_jsonb(ROW(o.*)) FROM orders o", []string{"orders.id"}, [][]string{{"orders.id"}}},
		{"opaque row binding", "SELECT to_jsonb(o.*) FROM report() o", []string{"orders.id"}, [][]string{nil}},
		{"count star", "SELECT count(*) FROM orders o", []string{"orders"}, [][]string{nil}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "v", Name: "v", Schema: "public", Kind: "view"})
			s.Definitions = []snapshot.Definition{{OwnerID: "v", SQL: tc.sql}}
			for i := range tc.want {
				id := []string{"v.first", "v.second", "v.third"}[i]
				s.Columns = append(s.Columns, snapshot.Column{ID: id, ObjectID: "v", Name: id, Position: i + 1})
			}
			for _, target := range tc.deps {
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|v|" + target, Kind: "selects", Source: "v", Target: target, Provenance: "catalog"})
			}
			if err := Analyze(t.Context(), s, nil); err != nil {
				t.Fatal(err)
			}
			for i, want := range tc.want {
				var got []string
				for _, e := range s.Relationships {
					if e.Source == []string{"v.first", "v.second", "v.third"}[i] && e.Kind == "selects" {
						got = append(got, e.Target)
					}
				}
				slices.Sort(got)
				if !slices.Equal(got, want) {
					t.Errorf("output %d lineage = %v, want %v", i+1, got, want)
				}
			}
		})
	}
}

func TestSQLBodyWholeRowLineage(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		deps, want []string
	}{
		{"table dependency", "SELECT to_jsonb(o.*) FROM orders o LIMIT 1", []string{"orders"},
			[]string{"orders catalog", "orders.Display Name parsed", "orders.customer_id parsed", "orders.id parsed", "orders.total parsed"}},
		{"exact column dependency", "SELECT jsonb_build_array(o, o.total) FROM orders o ORDER BY o.id LIMIT 1", []string{"orders.id"},
			[]string{"orders.Display Name parsed", "orders.customer_id parsed", "orders.id catalog", "orders.total parsed"}},
		{"plain unconfirmed column", "SELECT o.total FROM orders o ORDER BY o.id LIMIT 1", []string{"orders.id"},
			[]string{"orders.id catalog"}},
		{"expanded star", "SELECT o.* FROM orders o ORDER BY o.id LIMIT 1", []string{"orders.id"},
			[]string{"orders.id catalog"}},
		{"count star", "SELECT count(*) FROM orders o", []string{"orders"}, []string{"orders catalog"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			for _, target := range tc.deps {
				s.Relationships = append(s.Relationships, snapshot.Relationship{
					ID: "depends-on|fn|" + target, Kind: "depends-on", Source: "fn", Target: target, Provenance: "catalog",
				})
			}
			r := snapshot.Routine{ID: "fn", Language: "sql", HasSQLBody: true,
				Definition: "CREATE FUNCTION f() RETURNS jsonb LANGUAGE SQL RETURN (" + tc.body + ")"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Kind == "reads" && e.Source == "fn" {
					got = append(got, e.Target+" "+e.Provenance)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("reads = %v, want %v", got, tc.want)
			}
			for _, e := range s.Evidence {
				if e.RelationshipID == "reads|fn|orders.id" && slices.Contains(tc.deps, "orders.id") {
					t.Errorf("exact read acquired parsed evidence: %+v", e)
				}
				if tc.name == "exact column dependency" && e.Start != nil && *e.Start == strings.Index(r.Definition, "o.total") {
					t.Errorf("uncorroborated scalar occurrence acquired evidence: %+v", e)
				}
			}
		})
	}
}

func TestPLExplicitWholeRowFieldConflict(t *testing.T) {
	for _, tc := range []struct {
		setting string
		want    []string
	}{
		{"use_column", []string{"orders.id parsed"}},
		{"use_variable", []string{"customers.id parsed", "orders parsed"}},
		{"error", []string{"customers fallback", "orders fallback"}},
	} {
		t.Run(tc.setting, func(t *testing.T) {
			body := "#variable_conflict " + tc.setting + "\nDECLARE o customers; BEGIN RETURN (SELECT (o.*).id FROM orders o); END;"
			s := scopeCatalog()
			r := snapshot.Routine{ID: "fn", Schema: "public", Language: "plpgsql", Body: body,
				Definition: "CREATE FUNCTION f() RETURNS integer LANGUAGE plpgsql AS $$" + body + "$$"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Kind == "reads" && e.Source == "fn" {
					got = append(got, e.Target+" "+e.Provenance)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("reads = %v, want %v", got, tc.want)
			}
		})
	}
}

func TestExplicitWholeRowField(t *testing.T) {
	for _, tc := range []struct {
		name, sql, span string
		want            []string
	}{
		{"alias", "SELECT (o.*).total FROM orders o", "(o.*).total", []string{"orders.total"}},
		{"schema", "SELECT (public.orders.*).total FROM public.orders", "(public.orders.*).total", []string{"orders.total"}},
		{"quoted", `SELECT ((o /* qualifier */ . *))."Display Name" FROM orders o`, `((o /* qualifier */ . *))."Display Name"`, []string{"orders.Display Name"}},
		{"local qualifier", "SELECT (SELECT (o.*).id FROM customers o) FROM orders o", "(o.*).id", []string{"customers.id", "orders"}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			r := snapshot.Routine{ID: "fn", Language: "sql", Body: tc.sql, Definition: tc.sql}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Kind == "reads" && e.Source == "fn" {
					got = append(got, e.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("reads = %v, want %v", got, tc.want)
			}
			start := strings.Index(r.Definition, tc.span)
			for _, e := range s.Evidence {
				if e.Start != nil && e.End != nil && *e.Start == start && *e.End == start+len(tc.span) {
					return
				}
			}
			t.Errorf("missing evidence covering %q", tc.span)
		})
	}
}
