package integration

import (
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseSeriesLineage(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	if _, err := db.Exec(t.Context(), `CREATE SCHEMA series_scope;
CREATE SCHEMA series_hidden;
CREATE TABLE series_scope.bounds (lo int, hi int, step int);
INSERT INTO series_scope.bounds VALUES (2,4,3);
CREATE FUNCTION series_scope.generate_series(text) RETURNS text LANGUAGE sql RETURN $1 || ' custom';
CREATE FUNCTION series_hidden.generate_series(text) RETURNS text LANGUAGE sql RETURN $1 || ' hidden';
CREATE FUNCTION series_hidden.generate_series(text,text) RETURNS text LANGUAGE sql RETURN $1 || $2;
CREATE FUNCTION pg_catalog.generate_series(named_start text, named_stop text DEFAULT 'z') RETURNS SETOF text LANGUAGE sql AS $$SELECT $1 || $2$$;
CREATE FUNCTION series_hidden.generate_series(text, VARIADIC int[]) RETURNS text LANGUAGE sql RETURN $1;
CREATE VIEW series_scope.paired AS SELECT n.* FROM series_scope.bounds a CROSS JOIN LATERAL ROWS FROM
 (pg_catalog.generate_series(a.lo,a.hi),pg_catalog.generate_series(a.step,a.step)) WITH ORDINALITY AS n(v,w,n);
CREATE VIEW series_scope.with_custom AS SELECT n.*, series_scope.generate_series('same'::text) AS note
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) WITH ORDINALITY AS n(v,n);
CREATE VIEW series_scope.with_excluded AS SELECT n.*, series_hidden.generate_series('same'::text) AS note
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) WITH ORDINALITY AS n(v,n);
CREATE VIEW series_scope.with_competitor AS SELECT n.v, series_hidden.generate_series('same'::text,'arity'::text) AS note
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) AS n(v);
CREATE VIEW series_scope.qualified AS SELECT n.v FROM series_scope.bounds a
 CROSS JOIN LATERAL pg_catalog.generate_series(named_start => a.lo::text) AS n(v);
CREATE VIEW series_scope.catalog_competitor AS SELECT n.v, pg_catalog.generate_series('same'::text) AS note
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) AS n(v);
CREATE VIEW series_scope.variadic_competitor AS SELECT n.v, series_hidden.generate_series('variadic'::text,1,2) AS note
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) AS n(v);`); err != nil {
		t.Fatal(err)
	}
	s := read(scan("--schema", "series_scope"))
	objects, columns := map[string]string{}, map[string]string{}
	for _, o := range s.Objects {
		objects[o.ID] = o.Name
	}
	for _, c := range s.Columns {
		columns[c.ID] = objects[c.ObjectID] + "." + c.Name
	}
	for _, d := range s.Definitions {
		if objects[d.OwnerID] == "with_custom" && !strings.Contains(d.SQL, "LATERAL generate_series(a.lo, a.hi)") {
			t.Fatalf("expected an unqualified deparsed builtin: %s", d.SQL)
		}
	}
	want := map[string][]string{
		"paired.v": {"bounds.hi", "bounds.lo"}, "paired.w": {"bounds.step"}, "paired.n": nil,
		"with_custom.v": {"bounds.hi", "bounds.lo"}, "with_custom.n": nil,
		"with_excluded.v": {"bounds.hi", "bounds.lo"}, "with_excluded.n": nil,
		"with_competitor.v": nil, "qualified.v": nil, "catalog_competitor.v": nil, "variadic_competitor.v": nil,
	}
	got := map[string][]string{}
	for _, e := range s.Relationships {
		if e.Kind == "selects" && e.Provenance == "parsed" && columns[e.Source] != "" {
			got[columns[e.Source]] = append(got[columns[e.Source]], columns[e.Target])
		}
	}
	for source, origins := range want {
		slices.Sort(got[source])
		if !slices.Equal(got[source], origins) {
			t.Errorf("%s origins = %v, want %v", source, got[source], origins)
		}
	}
}
