package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestViewOutputLineage(t *testing.T) {
	for _, tc := range []struct {
		name, sql string
		positions []int
		want      []string
	}{
		{"renamed and reordered", `SELECT o.total + o.id AS amount, o.id AS key FROM orders o WHERE o.customer_id > 0`, []int{1, 2}, []string{"output1 orders.id", "output1 orders.total", "output2 orders.id"}},
		{"set branches", `SELECT o.total FROM orders o UNION ALL SELECT o.id FROM orders o`, []int{1}, []string{"output1 orders.id", "output1 orders.total"}},
		{"recursive rotation", `WITH RECURSIVE r(x,y,z,n) AS (SELECT id,total,customer_id,0 FROM orders UNION ALL SELECT y,z,x,n+1 FROM r WHERE n<3) SELECT x FROM r`, []int{1}, []string{"output1 orders.customer_id", "output1 orders.id", "output1 orders.total"}},
		{"recursive self", `WITH RECURSIVE r(x,y,n) AS (SELECT id,total,0 FROM orders UNION ALL SELECT x,y,n+1 FROM r WHERE n<3) SELECT x FROM r`, []int{1}, []string{"output1 orders.id"}},
		{"exists discarded target", `SELECT EXISTS(SELECT total FROM orders WHERE id=1)`, []int{1}, nil},
		{"exists SRF", `SELECT EXISTS(SELECT pg_catalog.generate_series(1,total) FROM orders)`, []int{1}, []string{"output1 orders.total"}},
		{"exists intersect", `SELECT EXISTS(SELECT total FROM orders INTERSECT SELECT id FROM orders)`, []int{1}, []string{"output1 orders.id", "output1 orders.total"}},
		{"lateral series and ordinality", `SELECT seq.v,seq.n FROM orders, LATERAL pg_catalog.generate_series(id,total) WITH ORDINALITY AS seq(v,n)`, []int{1, 2}, []string{"output1 orders.id", "output1 orders.total"}},
		{"paired series and ordinality", `SELECT seq.v,seq.w,seq.n FROM orders o, LATERAL ROWS FROM (pg_catalog.generate_series(o.id,o.total),pg_catalog.generate_series(o.customer_id,o.customer_id)) WITH ORDINALITY AS seq(v,w,n)`, []int{1, 2, 3}, []string{"output1 orders.id", "output1 orders.total", "output2 orders.customer_id"}},
		{"series after explicit output definitions", `SELECT seq.v,seq.w,seq.n FROM orders o, LATERAL ROWS FROM (custom(o.id) AS (a int,b int),pg_catalog.generate_series(o.total,o.total)) WITH ORDINALITY AS seq(u,v,w,n)`, []int{1, 2, 3}, []string{"output2 orders.total"}},
		{"series after unknown width", `SELECT seq.v,seq.w,seq.n FROM orders o, LATERAL ROWS FROM (custom(o.id),pg_catalog.generate_series(o.total,o.total)) WITH ORDINALITY AS seq(v,w,n)`, []int{1, 2, 3}, nil},
		{"series before unknown width", `SELECT seq.v,seq.w,seq.ordinality FROM orders o, LATERAL ROWS FROM (pg_catalog.generate_series(o.id,o.total),custom(o.customer_id)) WITH ORDINALITY AS seq(v,w)`, []int{1, 2, 3}, []string{"output1 orders.id", "output1 orders.total"}},
		{"xmltable value lineage", `SELECT x.value, x.seq FROM orders o, XMLTABLE('/r' PASSING (o.total::text::xml)
			COLUMNS value int PATH (o."Display Name") DEFAULT o.customer_id, seq FOR ORDINALITY, sibling int DEFAULT o.id) x`,
			[]int{1, 2}, []string{"output1 orders.customer_id", "output1 orders.total"}},
		{"json_table nested value lineage", `SELECT j.value, j.seq FROM orders o, JSON_TABLE(to_jsonb(o.total), '$'
			PASSING o.customer_id AS arg COLUMNS (sibling int DEFAULT 3 ON EMPTY,
				NESTED PATH '$' COLUMNS (value int PATH '$ ? (@ > $arg)' DEFAULT 4 ON ERROR, seq FOR ORDINALITY))) j WHERE o.id > 0`,
			[]int{1, 2}, []string{"output1 orders.customer_id", "output1 orders.total"}},
		{"except", `SELECT total FROM orders EXCEPT SELECT id FROM orders`, []int{1}, []string{"output1 orders.total"}},
		{"except all", `SELECT total FROM orders EXCEPT ALL SELECT id FROM orders`, []int{1}, []string{"output1 orders.total"}},
		{"known star", `SELECT q.* FROM (SELECT o.total, o.id FROM orders o) q`, []int{1, 2}, []string{"output1 orders.total", "output2 orders.id"}},
		{"unknown star", `SELECT (ROW(o.total, o.id)).*, o.id FROM orders o`, []int{1, 2}, nil},
		{"width mismatch", `SELECT o.total FROM orders o`, []int{1, 2}, nil},
		{"position gap", `SELECT o.total, o.id FROM orders o`, []int{1, 3}, nil},
		{"uncorroborated column", `SELECT o."Display Name" FROM orders o`, []int{1}, nil},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "visible", Name: "visible", Schema: "public", Kind: "view"})
			for i := len(tc.positions) - 1; i >= 0; i-- {
				name := []string{"output1", "output2", "output3"}[i]
				s.Columns = append(s.Columns, snapshot.Column{ID: name, ObjectID: "visible", Name: name, Position: tc.positions[i]})
			}
			s.Definitions = []snapshot.Definition{{OwnerID: "visible", SQL: tc.sql}}
			for _, target := range []string{"orders.total", "orders.id", "orders.customer_id"} {
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|visible|" + target, Source: "visible", Target: target, Kind: "selects", Provenance: "catalog"})
			}
			if err := Analyze(t.Context(), s, nil); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == "output1" || e.Source == "output2" || e.Source == "output3" {
					if e.Kind != "selects" || e.Provenance != "parsed" {
						t.Errorf("unexpected output relationship: %+v", e)
					}
					got = append(got, e.Source+" "+e.Target)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("output lineage = %v, want %v", got, tc.want)
			}
		})
	}
}

func TestBuiltinSeriesProof(t *testing.T) {
	call := func(schema string, named ...string) node {
		parts := []any{node{"String": node{"sval": "generate_series"}}}
		if schema != "" {
			parts = append([]any{node{"String": node{"sval": schema}}}, parts...)
		}
		args := make([]any, len(named))
		for i, arg := range named {
			if arg != "" {
				args[i] = node{"NamedArgExpr": node{"name": arg}}
			}
		}
		return node{"funcname": parts, "args": args}
	}
	s := scopeCatalog()
	a := &analyzer{catalog: &catalog{s: s}, r: snapshot.Routine{ID: "v"}}
	if a.builtinSeries(call("", "", "")) || !a.builtinSeries(call("pg_catalog", "", "")) {
		t.Fatal("qualification must establish the builtin when there is no native capture")
	}
	s.SeriesOverloadViews = map[string][]snapshot.SeriesOverload{"v": {{Schema: "other", Parameters: []snapshot.CallParameter{{Name: "lo"}, {Name: "hi"}, {Defaulted: true}}}}}
	if a.builtinSeries(call("", "", "")) || !a.builtinSeries(call("pg_catalog", "", "")) {
		t.Fatal("only unqualified calls can match the recorded overload in another schema")
	}
	s.SeriesOverloadViews["v"][0].Schema = "pg_catalog"
	if a.builtinSeries(call("pg_catalog", "", "")) || a.builtinSeries(call("pg_catalog", "lo", "hi")) {
		t.Fatal("the pg_catalog custom overload accepts this positional or named call")
	}
	if !a.builtinSeries(call("pg_catalog", "start", "stop")) {
		t.Fatal("the named arguments rule out the recorded overload")
	}
}

func TestRecursiveEvidenceSites(t *testing.T) {
	const sql = `WITH RECURSIVE r(x,y,z,step) AS (
 SELECT id,total,customer_id,length("Display Name") FROM orders
 UNION ALL SELECT r.y+r.y,z,x,step+1 FROM r WHERE step<4
) SELECT r.x FROM r`
	s := scopeCatalog()
	routine := snapshot.Routine{ID: "rotation", Language: "sql", Body: sql, Definition: "CREATE FUNCTION f() RETURNS SETOF int LANGUAGE sql AS $$" + sql + "$$"}
	if err := Analyze(t.Context(), s, []snapshot.Routine{routine}); err != nil {
		t.Fatal(err)
	}
	start := strings.Index(routine.Definition, "r.y")
	for _, pos := range []int{start, start + len("r.y+"), strings.LastIndex(routine.Definition, "r.x")} {
		var got []string
		for _, evidence := range s.Evidence {
			if evidence.Start != nil && *evidence.Start == pos {
				got = append(got, evidence.RelationshipID)
			}
		}
		slices.Sort(got)
		if !slices.Equal(got, []string{"reads|rotation|orders.customer_id", "reads|rotation|orders.id", "reads|rotation|orders.total"}) {
			t.Errorf("evidence at %d = %v", pos, got)
		}
	}
}
