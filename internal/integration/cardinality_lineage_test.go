package integration

import (
	"slices"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseCardinalityLineage(t *testing.T, db *pgx.Conn, major int, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	if _, err := db.Exec(t.Context(), `CREATE SCHEMA cardinality;
CREATE TABLE cardinality.inputs (id int, n int, tie_key int, doc jsonb);
INSERT INTO cardinality.inputs VALUES (1,0,1,'{"one":10,"two":20}'), (2,1,1,'{"one":11,"two":21}');
CREATE FUNCTION cardinality.max(int) RETURNS int LANGUAGE sql IMMUTABLE RETURN $1;
CREATE VIEW cardinality.results AS SELECT i.id,
 EXISTS(SELECT 1 FROM (SELECT tie_key AS id FROM cardinality.inputs ORDER BY id FETCH FIRST 1 ROW WITH TIES) q OFFSET 1) AS tied,
 EXISTS(SELECT 1 FROM (SELECT tie_key FROM cardinality.inputs ORDER BY 1 FETCH FIRST 1 ROW ONLY) q OFFSET 1) AS limited,
 EXISTS(SELECT count(*) FROM generate_series(1,i.n)) AS aggregate_exists,
 EXISTS(SELECT max(s.n) FROM generate_series(1,i.n) s(n)) AS max_exists,
 EXISTS(SELECT cardinality.max(1) FROM generate_series(1,i.n)) AS scalar_exists,
 EXISTS(SELECT count(*) OVER () FROM generate_series(1,i.n)) AS window_exists,
 EXISTS(SELECT 1 FROM generate_series(1,i.n) HAVING count(*) > 0) AS having_exists,
 EXISTS(SELECT generate_series(1,count(*)::int) FROM generate_series(1,i.n)) AS target_srf_exists
 FROM cardinality.inputs i;`); err != nil {
		t.Fatal(err)
	}
	for _, row := range []struct {
		id       int
		hasInput bool
	}{{1, false}, {2, true}} {
		var got [8]bool
		err := db.QueryRow(t.Context(), `SELECT tied, limited, aggregate_exists, max_exists, scalar_exists,
window_exists, having_exists, target_srf_exists FROM cardinality.results WHERE id=$1`, row.id).
			Scan(&got[0], &got[1], &got[2], &got[3], &got[4], &got[5], &got[6], &got[7])
		if want := [8]bool{true, false, true, true, row.hasInput, row.hasInput, row.hasInput, row.hasInput}; err != nil || got != want {
			t.Fatalf("row %d: cardinality = %v, want %v (error %v)", row.id, got, want, err)
		}
	}
	want := map[string][]string{
		"results.tied":              {"inputs.tie_key"},
		"results.limited":           nil,
		"results.aggregate_exists":  nil,
		"results.max_exists":        nil,
		"results.scalar_exists":     {"inputs.n"},
		"results.window_exists":     {"inputs.n"},
		"results.having_exists":     {"inputs.n"},
		"results.target_srf_exists": {"inputs.n"},
	}
	if major >= 17 {
		if _, err := db.Exec(t.Context(), `CREATE VIEW cardinality.json_values AS SELECT i.id, j.one, j.two
 FROM cardinality.inputs i, JSON_TABLE(i.doc, '$' PASSING i.id AS unused, i.n AS cutoff
 COLUMNS (one int PATH '$.one', two int PATH '$.two ? (@ > $cutoff)')) j;`); err != nil {
			t.Fatal(err)
		}
		var one, two int
		if err := db.QueryRow(t.Context(), "SELECT one,two FROM cardinality.json_values WHERE id=2").Scan(&one, &two); err != nil || one != 11 || two != 21 {
			t.Fatalf("JSON_TABLE values = %d, %d (error %v)", one, two, err)
		}
		want["json_values.one"] = []string{"inputs.doc"}
		want["json_values.two"] = []string{"inputs.doc", "inputs.n"}
	}
	s := read(scan("--schema", "cardinality"))
	objects := map[string]string{}
	for _, o := range s.Objects {
		objects[o.ID] = o.Name
	}
	columns := map[string]string{}
	for _, c := range s.Columns {
		columns[c.ID] = objects[c.ObjectID] + "." + c.Name
	}
	got := map[string][]string{}
	for _, e := range s.Relationships {
		name := columns[e.Source]
		if _, ok := want[name]; ok && e.Kind == "selects" && e.Provenance == "parsed" {
			got[name] = append(got[name], columns[e.Target])
		}
	}
	for name, expected := range want {
		slices.Sort(got[name])
		if !slices.Equal(got[name], expected) {
			t.Errorf("%s lineage = %v, want %v", name, got[name], expected)
		}
	}
}
