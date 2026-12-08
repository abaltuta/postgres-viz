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
INSERT INTO series_scope.bounds VALUES (2,0,3);
CREATE FUNCTION series_scope.generate_series(text) RETURNS text LANGUAGE sql RETURN $1 || ' custom';
CREATE FUNCTION series_scope.echo_set(int) RETURNS SETOF int LANGUAGE sql AS $$SELECT $1 WHERE $1 > 0$$;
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
 FROM series_scope.bounds a CROSS JOIN LATERAL pg_catalog.generate_series(a.lo,a.hi) AS n(v);
CREATE VIEW series_scope.exists_scalar AS
 SELECT EXISTS(SELECT abs(hi) FROM series_scope.bounds) AS v;
CREATE VIEW series_scope.exists_mixed AS
 SELECT EXISTS(SELECT pg_catalog.generate_series(1, hi), abs(lo) FROM series_scope.bounds) AS v;
CREATE VIEW series_scope.exists_range AS
 SELECT b.hi, EXISTS(SELECT 1 FROM pg_catalog.generate_series(1, b.hi)) AS v
 FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_derived AS
 SELECT b.hi, EXISTS(SELECT 1 FROM (SELECT pg_catalog.generate_series(1, b.hi), abs(b.lo)) q) AS v
 FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_cte AS
 SELECT b.hi, EXISTS(WITH q AS (SELECT pg_catalog.generate_series(1, b.hi), abs(b.lo)) SELECT 1 FROM q) AS v
 FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_unused_cte AS
 SELECT EXISTS(WITH q AS (SELECT pg_catalog.generate_series(1, hi) FROM series_scope.bounds) SELECT 1) AS v;
CREATE VIEW series_scope.exists_scalar_range AS
 SELECT EXISTS(SELECT 1 FROM abs(b.lo)) AS v FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_custom_scalar_range AS
 SELECT EXISTS(SELECT 1 FROM series_scope.generate_series(b.lo::text)) AS v FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_custom_srf_range AS
 SELECT b.hi, EXISTS(SELECT 1 FROM series_scope.echo_set(b.hi)) AS v FROM series_scope.bounds b;
CREATE VIEW series_scope.exists_except AS
 SELECT EXISTS(SELECT hi FROM series_scope.bounds EXCEPT SELECT lo FROM series_scope.bounds) AS v;
CREATE TABLE series_scope.items(k int, val int, xs int[], doc xml);
INSERT INTO series_scope.items VALUES (0,77,'{}','<d/>'),(2,88,'{1,2}','<d><a>1</a></d>');
CREATE FUNCTION series_scope.unnest(int) RETURNS int LANGUAGE sql RETURN $1;
CREATE VIEW series_scope.exists_unnest_from AS
 SELECT k, EXISTS(SELECT 1 FROM unnest(xs) g) AS v FROM series_scope.items;
CREATE VIEW series_scope.exists_unnest_target AS
 SELECT k, EXISTS(SELECT unnest(xs)) AS v FROM series_scope.items;
CREATE VIEW series_scope.exists_unnest_scalar AS
 SELECT EXISTS(SELECT 1 FROM series_scope.unnest(k)) AS v FROM series_scope.items;
CREATE VIEW series_scope.exists_xmltable AS
 SELECT k, EXISTS(SELECT 1 FROM XMLTABLE('/d/a' PASSING items.doc COLUMNS a int PATH '.' DEFAULT items.val)) AS v
 FROM series_scope.items;
CREATE VIEW series_scope.exists_left_series AS
 SELECT k, EXISTS(SELECT 1 FROM (VALUES(1)) q LEFT JOIN LATERAL generate_series(1,items.k) g ON true) AS v
 FROM series_scope.items;
CREATE VIEW series_scope.exists_filtered_left_series AS
 SELECT k, EXISTS(SELECT 1 FROM (VALUES(1)) q LEFT JOIN LATERAL
 (SELECT 1 AS n FROM generate_series(1,items.k)) g ON true WHERE g.n IS NOT NULL) AS v
 FROM series_scope.items;
CREATE VIEW series_scope.exists_left_series_having AS
 SELECT k, EXISTS(SELECT 1 FROM (VALUES(1)) q LEFT JOIN LATERAL generate_series(1,items.k) g ON true HAVING count(*) > 1) AS v
 FROM series_scope.items;
CREATE VIEW series_scope.exists_left_series_offset AS
 SELECT k, EXISTS(SELECT 1 FROM (SELECT 1 FROM (VALUES(1)) q LEFT JOIN LATERAL generate_series(1,items.k) g ON true) s OFFSET 1) AS v
 FROM series_scope.items;
CREATE VIEW series_scope.exists_distinct_derived AS
 SELECT EXISTS(SELECT 1 FROM (SELECT DISTINCT val FROM series_scope.items) q OFFSET 1) AS v;
CREATE VIEW series_scope.exists_grouped_cte AS
 WITH q AS (SELECT val AS key FROM series_scope.items GROUP BY key)
 SELECT EXISTS(SELECT 1 FROM q r(renamed) OFFSET 1) AS v;
CREATE TABLE series_scope.records(a int, b int);
INSERT INTO series_scope.records VALUES (101,909);
CREATE VIEW series_scope.row_fields AS
 SELECT (ROW(a,b)).f1 AS left_value, (ROW(a,b)).f2 AS right_value FROM series_scope.records;
CREATE VIEW series_scope.named_row_fields AS
 SELECT (ROW(b,a)::series_scope.records).a AS left_value, (ROW(b,a)::series_scope.records).b AS right_value
 FROM series_scope.records;
CREATE TYPE series_scope.record_type AS (first int, second int);
CREATE VIEW series_scope.standalone_row_fields AS
 SELECT (ROW(b,a)::series_scope.record_type).first AS left_value, (ROW(b,a)::series_scope.record_type).second AS right_value
 FROM series_scope.records;
CREATE VIEW series_scope.derived_row_fields AS
 SELECT (q.rec).a AS left_value, (q.rec).b AS right_value
 FROM (SELECT p AS rec FROM (SELECT a,b FROM series_scope.records) p) q;
CREATE TABLE series_scope.docs(k int, payload jsonb, xs int[], pct numeric, seed int);
INSERT INTO series_scope.docs VALUES (1,'[]','{}',0,1),(2,'[7,8]','{7}',100,2);
CREATE TABLE series_scope.sampled(z int);
INSERT INTO series_scope.sampled VALUES (8);
CREATE FUNCTION series_hidden.jsonb_array_elements(text) RETURNS int LANGUAGE sql RETURN 42;
CREATE FUNCTION pg_catalog.generate_subscripts(text,int) RETURNS int LANGUAGE sql RETURN 42;
CREATE VIEW series_scope.exists_json_pinned AS
 SELECT k, EXISTS(SELECT 1 FROM jsonb_array_elements(payload)) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_json_scalar AS
 SELECT k, EXISTS(SELECT 1 FROM series_hidden.jsonb_array_elements(payload::text)) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_subscripts AS
 SELECT k, EXISTS(SELECT 1 FROM pg_catalog.generate_subscripts(xs,1)) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_subscripts_scalar AS
 SELECT k, EXISTS(SELECT 1 FROM pg_catalog.generate_subscripts(payload::text,1)) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_sample AS
 SELECT k, EXISTS(SELECT 1 FROM series_scope.sampled TABLESAMPLE BERNOULLI(docs.pct) REPEATABLE(docs.seed)) AS v
 FROM series_scope.docs;`); err != nil {
		t.Fatal(err)
	}
	var jsonTable bool
	if err := db.QueryRow(t.Context(), "SELECT current_setting('server_version_num')::int >= 170000").Scan(&jsonTable); err != nil {
		t.Fatal(err)
	}
	if jsonTable {
		if _, err := db.Exec(t.Context(), `CREATE VIEW series_scope.exists_json_table AS
 SELECT k, EXISTS(SELECT 1 FROM JSON_TABLE(payload, '$[*] ? (@ >= $"cut off" && "$ignored" == "$ignored")'
 PASSING k AS "cut off", pct AS ignored COLUMNS (v int PATH '$' DEFAULT seed + 0 ON EMPTY))) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_json_nested AS
 SELECT k, EXISTS(SELECT 1 FROM JSON_TABLE(payload, '$' PASSING k AS cutoff
 COLUMNS (NESTED PATH '$[*] ? (@ >= $cutoff)' COLUMNS (val int PATH '$')))) AS v FROM series_scope.docs;
CREATE VIEW series_scope.exists_json_nested_offset AS
 SELECT k, EXISTS(SELECT 1 FROM JSON_TABLE(payload, '$' PASSING k AS cutoff
 COLUMNS (NESTED PATH '$[*] ? (@ >= $cutoff)' COLUMNS (val int PATH '$'))) OFFSET 1) AS v FROM series_scope.docs;`); err != nil {
			t.Fatal(err)
		}
	}
	for view, want := range map[string][]int32{
		"row_fields": {101, 909}, "named_row_fields": {909, 101}, "standalone_row_fields": {909, 101}, "derived_row_fields": {101, 909},
	} {
		var result []int32
		if err := db.QueryRow(t.Context(), "SELECT ARRAY[left_value,right_value] FROM "+pgx.Identifier{"series_scope", view}.Sanitize()).Scan(&result); err != nil || !slices.Equal(result, want) {
			t.Fatalf("%s PostgreSQL values = %v, want %v: %v", view, result, want, err)
		}
	}
	checks := map[string][]bool{"exists_json_pinned": {false, true}, "exists_json_scalar": {true, true},
		"exists_subscripts": {false, true}, "exists_subscripts_scalar": {true, true}, "exists_sample": {false, true}}
	if jsonTable {
		checks["exists_json_table"] = []bool{false, true}
		checks["exists_json_nested"] = []bool{true, true}
		checks["exists_json_nested_offset"] = []bool{false, true}
	}
	for view, want := range checks {
		var result []bool
		if err := db.QueryRow(t.Context(), "SELECT array_agg(v ORDER BY k) FROM "+pgx.Identifier{"series_scope", view}.Sanitize()).Scan(&result); err != nil || !slices.Equal(result, want) {
			t.Fatalf("%s PostgreSQL values = %v, want %v: %v", view, result, want, err)
		}
	}
	for _, view := range []string{"exists_range", "exists_derived", "exists_cte", "exists_custom_srf_range"} {
		var count int
		if err := db.QueryRow(t.Context(), "SELECT count(*) FROM "+pgx.Identifier{"series_scope", view}.Sanitize()+" WHERE v = (hi > 0)").Scan(&count); err != nil || count != 2 {
			t.Fatalf("%s PostgreSQL cardinality check = %d matching rows, want 2: %v", view, count, err)
		}
	}
	for _, view := range []string{"exists_unnest_from", "exists_unnest_target", "exists_xmltable", "exists_left_series",
		"exists_left_series_offset", "exists_filtered_left_series", "exists_left_series_having"} {
		var results []bool
		query := "SELECT array_agg(v ORDER BY k) FROM " + pgx.Identifier{"series_scope", view}.Sanitize()
		want := []bool{view == "exists_left_series", true}
		if err := db.QueryRow(t.Context(), query).Scan(&results); err != nil || !slices.Equal(results, want) {
			t.Fatalf("%s PostgreSQL values = %v, want %v: %v", view, results, want, err)
		}
	}
	for _, val := range []int{88, 77} {
		if _, err := db.Exec(t.Context(), "UPDATE series_scope.items SET val = $1 WHERE k = 2", val); err != nil {
			t.Fatal(err)
		}
		for _, view := range []string{"exists_distinct_derived", "exists_grouped_cte"} {
			var result bool
			want := val == 88
			if err := db.QueryRow(t.Context(), "SELECT v FROM "+pgx.Identifier{"series_scope", view}.Sanitize()).Scan(&result); err != nil || result != want {
				t.Fatalf("%s PostgreSQL value = %t, want %t: %v", view, result, want, err)
			}
		}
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
		"exists_scalar.v": nil, "exists_mixed.v": {"bounds.hi"}, "exists_except.v": {"bounds.hi", "bounds.lo"},
		"exists_range.v": {"bounds.hi"}, "exists_derived.v": {"bounds.hi"}, "exists_cte.v": {"bounds.hi"},
		"exists_unused_cte.v": nil, "exists_scalar_range.v": nil, "exists_custom_scalar_range.v": nil,
		"exists_custom_srf_range.v": {"bounds.hi"},
		"exists_unnest_from.v":      {"items.xs"}, "exists_unnest_target.v": {"items.xs"}, "exists_unnest_scalar.v": nil,
		"exists_xmltable.v":    {"items.doc"},
		"exists_left_series.v": nil, "exists_left_series_offset.v": {"items.k"}, "exists_filtered_left_series.v": {"items.k"},
		"exists_left_series_having.v": {"items.k"},
		"exists_distinct_derived.v":   {"items.val"}, "exists_grouped_cte.v": {"items.val"},
		"row_fields.left_value": {"records.a"}, "row_fields.right_value": {"records.b"},
		"named_row_fields.left_value": {"records.b"}, "named_row_fields.right_value": {"records.a"},
		"standalone_row_fields.left_value": {"records.b"}, "standalone_row_fields.right_value": {"records.a"},
		"derived_row_fields.left_value": {"records.a"}, "derived_row_fields.right_value": {"records.b"},
		"exists_json_pinned.v": {"docs.payload"}, "exists_json_scalar.v": nil,
		"exists_subscripts.v": {"docs.xs"}, "exists_subscripts_scalar.v": nil, "exists_sample.v": {"docs.pct", "docs.seed"},
	}
	if jsonTable {
		want["exists_json_table.v"] = []string{"docs.k", "docs.payload"}
		want["exists_json_nested.v"] = []string{"docs.payload"}
		want["exists_json_nested_offset.v"] = []string{"docs.k", "docs.payload"}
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
