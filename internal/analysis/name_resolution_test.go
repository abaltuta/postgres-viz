package analysis

import (
	"slices"
	"strings"
	"testing"
	"unicode/utf16"

	"postgres-viz/internal/snapshot"
)

func TestProjectedNameResolution(t *testing.T) {
	cases := []struct {
		name, query string
		targets     []string
		ambiguous   bool
	}{
		{"same output", "SELECT id AS x, id AS x FROM audit ORDER BY x", []string{"audit.id"}, false},
		{"qualified same output", "SELECT id AS x, t.id AS x FROM audit t ORDER BY x", []string{"audit.id"}, false},
		{"joined same output", "SELECT note AS x, t.note AS x FROM audit t JOIN orders o ON true ORDER BY x", []string{"audit.note", "orders"}, false},
		{"distinct self join slots", "SELECT l.id AS x, r.id AS x FROM audit l JOIN audit r ON true ORDER BY x", []string{"audit", "audit.id"}, true},
		{"distinct CTE slots", "WITH t AS (SELECT id FROM audit) SELECT l.id AS x, r.id AS x FROM t l, t r ORDER BY x", []string{"audit", "audit.id"}, true},
		{"distinct except slots", "SELECT id AS x, id AS x FROM audit EXCEPT SELECT 1, 1 ORDER BY x", []string{"audit", "audit.id"}, true},
		{"same expression", "SELECT id+1 AS x, id+1 AS x FROM audit ORDER BY x", []string{"audit.id"}, false},
		{"different expressions", "SELECT id+1 AS x, id+2 AS x FROM audit ORDER BY x", []string{"audit", "audit.id"}, true},
		{"group input precedence", "SELECT 1 AS id, 2 AS id FROM audit GROUP BY id", []string{"audit.id"}, false},
		{"hidden using alias", "SELECT (SELECT m.id FROM (orders JOIN customers USING(id) AS m) AS j LIMIT 1) FROM audit m", []string{"audit.id", "customers.id", "orders.id"}, false},
		{"visible using alias", "SELECT m.id FROM orders JOIN customers USING(id) AS m", []string{"customers.id", "orders.id"}, false},
		{"same merged slot", "SELECT id AS x, m.id AS x FROM orders FULL JOIN customers USING(id) AS m ORDER BY x", []string{"customers.id", "orders.id"}, false},
		{"distinct merged slot", "SELECT l.id AS x, m.id AS x FROM audit l FULL JOIN audit r USING(id) AS m ORDER BY x", []string{"audit", "audit.id"}, true},
		{"exists target and predicate reads", "SELECT EXISTS(SELECT total FROM orders WHERE id=1)", []string{"orders.id", "orders.total"}, false},
		{"named composite", "SELECT (p).note", []string{"audit.note"}, false},
		{"range precedence", "SELECT (p).name FROM customers p", []string{"customers.name"}, false},
		{"column precedence", "SELECT (p).note FROM (SELECT id AS p FROM customers) s", []string{"customers.id"}, false},
	}
	s := scopeCatalog()
	var routines []snapshot.Routine
	for _, tc := range cases {
		routines = append(routines, snapshot.Routine{ID: tc.name, Language: "sql", Args: "p public.audit", Schema: "public", Body: tc.query,
			Definition: "CREATE FUNCTION f(p public.audit) RETURNS record LANGUAGE sql AS $$" + tc.query + "$$"})
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	for _, e := range s.Evidence {
		if e.OwnerID == "hidden using alias" && e.RelationshipID != "reads|hidden using alias|audit.id" {
			t.Errorf("correlated projection evidence points to inner join key: %+v", e)
		}
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var got []string
			for _, r := range s.Relationships {
				if r.Source == tc.name {
					got = append(got, r.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.targets) {
				t.Errorf("targets %v, want %v", got, tc.targets)
			}
			ambiguous := false
			for _, d := range s.Diagnostics.Unresolved {
				if d.OwnerID == tc.name {
					if d.Reason != "ambiguous" {
						t.Errorf("unexpected diagnostic %+v", d)
					}
					ambiguous = true
				}
			}
			if ambiguous != tc.ambiguous {
				t.Errorf("ambiguous %v, want %v", ambiguous, tc.ambiguous)
			}
		})
	}
}

func TestColumnSourceTokens(t *testing.T) {
	body := `SELECT '🧾', (a).id, a /* qualifier */ . note, U&"i\0064", U&"n!006fte" UESCAPE '!' FROM audit a`
	s := scopeCatalog()
	if err := Analyze(t.Context(), s, []snapshot.Routine{{ID: "f", Language: "sql", Schema: "public", Body: body}}); err != nil {
		t.Fatal(err)
	}
	want := map[string]string{`(a).id`: "audit.id", `a /* qualifier */ . note`: "audit.note", `U&"i\0064"`: "audit.id", `U&"n!006fte" UESCAPE '!'`: "audit.note"}
	source := utf16.Encode([]rune(body))
	for _, e := range s.Evidence {
		if e.Start == nil || e.End == nil {
			t.Errorf("missing range for %v", e)
			continue
		}
		ref := string(utf16.Decode(source[*e.Start:*e.End]))
		if target, ok := want[ref]; !ok || e.RelationshipID != "reads|f|"+target {
			t.Errorf("unexpected %q -> %s", ref, e.RelationshipID)
			continue
		}
		delete(want, ref)
	}
	if len(want) > 0 {
		t.Errorf("missing ranges %v", want)
	}
}

func TestParenthesizedPLParameterConflict(t *testing.T) {
	s := scopeCatalog()
	var routines []snapshot.Routine
	for _, policy := range []string{"use_variable", "use_column", "error"} {
		body := "#variable_conflict " + policy + "\nBEGIN PERFORM (p).id FROM customers p; END"
		routines = append(routines, snapshot.Routine{ID: policy, Name: "f", Language: "plpgsql", Schema: "public", Args: "p public.audit", Body: body, Definition: "CREATE FUNCTION f(p public.audit) RETURNS void LANGUAGE plpgsql AS $$" + body + "$$"})
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	for policy, want := range map[string][]string{
		"use_variable": {"audit.id", "customers"},
		"use_column":   {"customers.id"},
		"error":        {"customers"},
	} {
		var got []string
		for _, e := range s.Relationships {
			if e.Source == policy {
				got = append(got, e.Target)
			}
		}
		slices.Sort(got)
		if !slices.Equal(got, want) {
			t.Errorf("%s reads %v, want %v", policy, got, want)
		}
	}
	ds := s.Diagnostics.Unresolved
	if len(ds) != 1 || ds[0].OwnerID != "error" || ds[0].Reason != "ambiguous" || ds[0].Identifier != "p" {
		t.Errorf("diagnostics: %+v", ds)
	}
}

func TestOuterJoinMergedLineage(t *testing.T) {
	s := scopeCatalog()
	var routines []snapshot.Routine
	for _, join := range []string{"LEFT", "RIGHT", "FULL"} {
		s.Objects = append(s.Objects, snapshot.Object{ID: join, Name: join, Kind: "view", Schema: "public"})
		s.Columns = append(s.Columns, snapshot.Column{ID: join + ".id", ObjectID: join, Name: "id", Position: 1})
		sql := "SELECT j.id FROM (orders " + join + " JOIN customers USING(id)) j"
		s.Definitions = append(s.Definitions, snapshot.Definition{OwnerID: join, SQL: sql})
		routines = append(routines, snapshot.Routine{ID: "routine" + join, Language: "sql", Schema: "public", Body: sql})
		for _, target := range []string{"orders.id", "customers.id"} {
			s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|" + join + "|" + target, Source: join, Target: target, Kind: "selects", Provenance: "catalog"})
		}
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	for join, want := range map[string]string{"LEFT": "orders.id", "RIGHT": "customers.id", "FULL": "customers.id orders.id"} {
		var got, reads []string
		for _, e := range s.Relationships {
			if e.Source == join+".id" {
				got = append(got, e.Target)
			}
			if e.Source == "routine"+join && e.Kind == "reads" {
				reads = append(reads, e.Target)
			}
		}
		slices.Sort(got)
		if strings.Join(got, " ") != want {
			t.Errorf("%s: got %v, want %s", join, got, want)
		}
		slices.Sort(reads)
		if !slices.Equal(reads, []string{"customers.id", "orders.id"}) {
			t.Errorf("%s join key reads: %v", join, reads)
		}
	}
}
