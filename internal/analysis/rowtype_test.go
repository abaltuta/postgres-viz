package analysis

import (
	"slices"
	"strings"
	"testing"
	"unicode/utf16"

	"postgres-viz/internal/snapshot"
)

func TestRecoveredLocalRowTypes(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		fields     map[string]string
	}{
		{"labeled rowtype", `<<scope>> DECLARE r orders%ROWTYPE;
BEGIN scope.r.total := 7; RETURN scope.r.total + 0; END scope`, map[string]string{"scope.r.total": "orders.total"}},
		{"quoted shadowed labels", `<<"outer.scope">> DECLARE "r.dot" orders%ROWTYPE;
BEGIN
  <<"inner.scope">> DECLARE "r.dot" audit%ROWTYPE;
  BEGIN
    "inner.scope"."r.dot"."v.dot" := 7;
    "outer.scope"."r.dot".total := 8;
    PERFORM "inner.scope"."r.dot"."v.dot", "outer.scope"."r.dot".total;
  END "inner.scope";
  RETURN 0;
END "outer.scope"`, map[string]string{`"inner.scope"."r.dot"."v.dot"`: "audit.v.dot", `"outer.scope"."r.dot".total`: "orders.total"}},
		{"write only", `<<scope>> DECLARE r orders%ROWTYPE;
BEGIN scope.r.total := (SELECT c.id FROM customers c); RETURN 0; END scope`, map[string]string{"c.id": "customers.id"}},
		{"short named type", `DECLARE r a.t;
BEGIN r.x := 7; PERFORM '𐐀', r.x; RETURN 0; END`, map[string]string{"r.x": "t.x"}},
		{"named types shadowed", `<<outer_scope>> DECLARE r a.t;
BEGIN
  <<inner_scope>> DECLARE r "a" /* keep
  source lines */ ."t.dot" := ROW(0);
  BEGIN
    r.y := 7;
    outer_scope.r.x := 8;
    PERFORM r.y, outer_scope.r.x;
  END inner_scope;
  RETURN 0;
END outer_scope`, map[string]string{"r.y": "t.dot.y", "outer_scope.r.x": "t.x"}},
		{"named read only", `DECLARE r a.t := ROW(1); BEGIN RETURN r.x; END`, map[string]string{"r.x": "t.x"}},
		{"unqualified named type", `DECLARE r t; BEGIN r.x := 7; RETURN r.x + 0; END`, map[string]string{"r.x": "t.x"}},
		{"rowtype array", `DECLARE r orders%ROWTYPE[]; BEGIN PERFORM cardinality(r); RETURN 0; END`, nil},
		{"named array", `DECLARE r a.t[]; BEGIN PERFORM cardinality(r); RETURN 0; END`, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects,
				snapshot.Object{ID: "t", Schema: "a", Name: "t", Kind: "table"},
				snapshot.Object{ID: "t.dot", Schema: "a", Name: "t.dot", Kind: "table"})
			s.Columns = append(s.Columns,
				snapshot.Column{ID: "t.x", ObjectID: "t", Name: "x", Position: 1},
				snapshot.Column{ID: "t.dot.y", ObjectID: "t.dot", Name: "y", Position: 1},
				snapshot.Column{ID: "audit.v.dot", ObjectID: "audit", Name: "v.dot", Position: 3})
			s.RowtypeRelations = map[string]map[string]string{
				"t":     {"a": "t"},
				"t.dot": {"a": "t.dot"},
			}
			def := "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$" + tc.body + "$$"
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: tc.body, Definition: def}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got, want []string
			for _, e := range s.Relationships {
				got = append(got, e.Provenance+" "+e.Kind+" "+e.Target)
			}
			for _, field := range tc.fields {
				want = append(want, "parsed reads "+field)
			}
			slices.Sort(got)
			slices.Sort(want)
			if !slices.Equal(got, want) {
				t.Errorf("relationships %v, want %v", got, want)
			}
			for reference, field := range tc.fields {
				start := len(utf16.Encode([]rune(def[:strings.LastIndex(def, reference)])))
				end := start + len(utf16.Encode([]rune(reference)))
				if !slices.ContainsFunc(s.Evidence, func(e snapshot.Evidence) bool {
					return e.RelationshipID == "reads|f|"+field && e.Start != nil && e.End != nil && *e.Start == start && *e.End == end
				}) {
					t.Errorf("no evidence for read of %s at %q (%d:%d): %+v", field, reference, start, end, s.Evidence)
				}
			}
			if len(s.Diagnostics.Warnings)+len(s.Diagnostics.Unresolved) > 0 {
				t.Errorf("diagnostics %+v", s.Diagnostics)
			}
		})
	}
}

func TestLocalRowTypeRecoveryRejectsUnprovenFields(t *testing.T) {
	for _, tc := range []struct{ name, body string }{
		{"unknown label", `<<scope>> DECLARE r orders%ROWTYPE; BEGIN other.r.total := 7; RETURN 0; END scope`},
		{"unknown labeled field", `<<scope>> DECLARE r orders%ROWTYPE; BEGIN scope.r.missing := 7; RETURN 0; END scope`},
		{"unknown named field", `DECLARE r public.orders; BEGIN r.missing := 7; RETURN 0; END`},
		{"array", `DECLARE r public.orders[]; BEGIN r.total := 7; RETURN 0; END`},
		{"scalar alias", `DECLARE r int; BEGIN r.total := 7; RETURN 0; END`},
		{"unknown type", `DECLARE r public.absent; BEGIN r.total := 7; RETURN 0; END`},
		{"uncaptured competing type", `DECLARE r orders; BEGIN r.total := 7; RETURN 0; END`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "int", Schema: "public", Name: "int", Kind: "table"})
			s.Columns = append(s.Columns, snapshot.Column{ID: "int.total", ObjectID: "int", Name: "total", Position: 1})
			s.RowtypeRelations = map[string]map[string]string{
				"int":    {"public": "int"},
				"orders": {"public": "orders", "omitted": ""},
			}
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: tc.body,
				Definition: "CREATE FUNCTION f() RETURNS int LANGUAGE plpgsql AS $$" + tc.body + "$$"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			if !slices.Contains(s.Diagnostics.Warnings, "1 routines required fallback analysis") {
				t.Errorf("diagnostics %+v", s.Diagnostics)
			}
		})
	}
}
