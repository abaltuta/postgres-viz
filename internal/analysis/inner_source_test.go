package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestInnerSourceShadowsOuterColumn(t *testing.T) {
	cases := []struct {
		name, label, source string
		outerRead           bool
	}{
		{"scalar unnest", "unnest", "unnest(ARRAY[1])", false},
		{"renamed scalar unnest", "unnest", "unnest(ARRAY[1]) AS u(n)", true},
		{"composite unnest", "name", "unnest(ARRAY[ROW(1, 'x')::customers]) AS u(first)", false},
		{"multi unnest", "id", "unnest(ARRAY[1], ARRAY[2]) AS u(k,id)", false},
		{"unknown shape", "value", "jsonb_each('{}') u", false},
		{"xmlparse", "xmlparse", "(SELECT XMLPARSE(DOCUMENT '<x/>')) q", false},
		{"xmlpi", "xmlpi", "(SELECT XMLPI(NAME x)) q", false},
		{"xmlconcat", "xmlconcat", "(SELECT XMLCONCAT('<x/>'::xml)) q", false},
		{"xmlforest", "xmlforest", "(SELECT XMLFOREST(1 AS x)) q", false},
		{"xmlroot", "xmlroot", "(SELECT XMLROOT('<x/>'::xml,VERSION '1.0')) q", false},
		{"json serialize", "json_serialize", "(SELECT JSON_SERIALIZE('1'::json RETURNING text)) q", false},
		{"json objectagg", "json_objectagg", "(SELECT JSON_OBJECTAGG('x':1)) q", false},
		{"json exists", "json_exists", "(SELECT JSON_EXISTS('1'::jsonb,'$')) q", false},
		{"json query", "json_query", "(SELECT JSON_QUERY('1'::jsonb,'$')) q", false},
		{"json value", "json_value", "(SELECT JSON_VALUE('1'::jsonb,'$')) q", false},
		{"overridden label", "xmlparse", "(SELECT XMLPARSE(DOCUMENT '<x/>') AS doc) q", true},
	}
	s := scopeCatalog()
	var routines []snapshot.Routine
	labels := map[string]bool{"id": true, "note": true}
	for _, tc := range cases {
		if !labels[tc.label] {
			s.Columns = append(s.Columns, snapshot.Column{ID: "audit." + tc.label, ObjectID: "audit", Name: tc.label, Position: len(labels) + 1})
			labels[tc.label] = true
		}
		routines = append(routines, snapshot.Routine{ID: tc.name, Language: "sql", Schema: "public",
			Body: "SELECT (SELECT " + tc.label + " FROM " + tc.source + ") FROM audit"})
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
		t.Errorf("diagnostics: %+v", s.Diagnostics)
	}
	for _, tc := range cases {
		want := "audit"
		if tc.outerRead {
			want += "." + tc.label
		}
		var got []string
		for _, e := range s.Relationships {
			if e.Source == tc.name && e.Kind == "reads" {
				got = append(got, e.Target)
			}
		}
		if !slices.Equal(got, []string{want}) {
			t.Errorf("%s reads %v, want %s", tc.name, got, want)
		}
	}
}

func TestNamedConflictKeyReads(t *testing.T) {
	s := scopeCatalog()
	for _, row := range [][]string{
		{"orders", "unique_key", "UNIQUE (id, customer_id) INCLUDE (total)"},
		{"customers", "unique_key", "PRIMARY KEY (id)"},
		{"orders", "exclusion", "EXCLUDE USING gist (total WITH =)"},
	} {
		id := row[0] + "." + row[1]
		s.Objects = append(s.Objects, snapshot.Object{ID: id, Kind: "constraint", Name: row[1], ParentID: row[0], Detail: row[2]})
	}
	for _, row := range [][]string{
		{"orders.unique_key", "constrains", "orders.id"}, {"orders.unique_key", "constrains", "orders.customer_id"},
		{"orders.unique_key", "depends-on", "orders.total"}, {"customers.unique_key", "constrains", "customers.id"},
		{"orders.exclusion", "constrains", "orders.total"},
	} {
		s.Relationships = append(s.Relationships, snapshot.Relationship{Source: row[0], Kind: row[1], Target: row[2], Provenance: "catalog"})
	}
	var routines []snapshot.Routine
	for _, action := range []string{"DO SELECT RETURNING 1", "DO UPDATE SET total=0", "DO NOTHING"} {
		name := "unique_key"
		if action == "DO NOTHING" {
			name = "exclusion"
		}
		routines = append(routines, snapshot.Routine{ID: action, Schema: "public", Language: "sql", Body: "INSERT INTO orders(id,customer_id) VALUES (1,2) ON CONFLICT ON CONSTRAINT " + name + " " + action})
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
		t.Errorf("diagnostics: %+v", s.Diagnostics)
	}
	for _, r := range routines {
		var got, want []string
		if r.ID == "DO NOTHING" {
			want = []string{"orders.total"}
		} else {
			want = []string{"orders.customer_id", "orders.id"}
		}
		for _, e := range s.Relationships {
			if e.Source == r.ID && e.Kind == "reads" {
				got = append(got, e.Target)
			}
		}
		slices.Sort(got)
		if !slices.Equal(got, want) {
			t.Errorf("%s reads %v, want %v", r.ID, got, want)
		}
	}
	for _, e := range s.Evidence {
		if strings.HasPrefix(e.RelationshipID, "reads|") && e.Start != nil {
			t.Errorf("unexpected key evidence %+v", e)
		}
	}
}
