package integration

import (
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseCompositeFields(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	if _, err := db.Exec(t.Context(), `CREATE SCHEMA field_shape;
CREATE SCHEMA field_hidden;
CREATE TABLE field_shape.pair (id int, payload text);
CREATE TABLE field_hidden.pair (id int, payload text);
CREATE DOMAIN field_shape.pair_domain AS field_shape.pair;
CREATE DOMAIN field_shape.pairs_domain AS field_shape.pair[];
CREATE TABLE field_shape.holder (rec field_shape.pair_domain, ix int, plain field_shape.pair);
CREATE TABLE field_shape.nested (rec field_shape.holder);
CREATE TABLE field_hidden.empty_row ();
INSERT INTO field_hidden.empty_row DEFAULT VALUES;
INSERT INTO field_shape.holder VALUES (ROW(1, 'known')::field_shape.pair, 1, ROW(2, 'coerced')::field_shape.pair);
CREATE FUNCTION field_shape.named(p field_shape.pair[]) RETURNS text LANGUAGE sql AS $$SELECT p[1].payload$$;
CREATE FUNCTION field_shape.positional(field_shape.pair[]) RETURNS text LANGUAGE sql AS $$SELECT $1[1].payload$$;
CREATE FUNCTION field_shape.multidimensional(p field_shape.pair[]) RETURNS text LANGUAGE sql AS $$SELECT p[1][1].payload$$;
CREATE FUNCTION field_shape.slice_element(p field_shape.pair[]) RETURNS text LANGUAGE sql AS $$SELECT (p[1:1])[1].payload$$;
CREATE FUNCTION field_shape.standard(p field_shape.pair[]) RETURNS text LANGUAGE sql RETURN p[1].payload;
CREATE FUNCTION field_shape.domain_read(p field_shape.pair_domain) RETURNS text LANGUAGE sql AS $$SELECT p.payload$$;
CREATE FUNCTION field_shape.domain_standard(p field_shape.pair_domain) RETURNS text LANGUAGE sql RETURN p.payload;
CREATE FUNCTION field_shape.array_domain_read(p field_shape.pairs_domain) RETURNS text LANGUAGE sql AS $$SELECT p[1].payload$$;
CREATE FUNCTION field_shape.index_read(p field_shape.pair[]) RETURNS text LANGUAGE sql AS $$SELECT p[h.ix].payload FROM field_shape.holder h$$;
CREATE FUNCTION field_shape.nested_read() RETURNS text LANGUAGE sql AS $$SELECT (n.rec).rec.payload FROM field_shape.nested n$$;
CREATE FUNCTION field_shape.nested_standard() RETURNS text LANGUAGE sql RETURN (SELECT (n.rec).rec.payload FROM field_shape.nested n);
CREATE FUNCTION field_shape.scalar_array(p text[]) RETURNS text LANGUAGE sql AS $$SELECT p[1]$$;
CREATE FUNCTION field_shape.slice_read(p field_shape.pair[]) RETURNS field_shape.pair[] LANGUAGE sql AS $$SELECT p[1:1]$$;
CREATE FUNCTION field_shape.omitted(p field_hidden.pair[]) RETURNS text LANGUAGE sql AS $$SELECT p[1].payload$$;
CREATE VIEW field_shape.nested_view AS SELECT (h.rec).payload FROM field_shape.holder h;
CREATE FUNCTION field_shape.project_values() RETURNS text LANGUAGE sql AS $$
  SELECT (v.rec).payload FROM field_shape.holder h, LATERAL (VALUES (h.rec), (h.rec)) v(rec) LIMIT 1
$$;
CREATE FUNCTION field_shape.project_union() RETURNS text LANGUAGE sql AS $$
  SELECT (v.rec).payload FROM (
    SELECT rec FROM field_shape.holder UNION ALL SELECT rec FROM field_shape.holder
  ) v LIMIT 1
$$;
CREATE FUNCTION field_shape.project_scalar() RETURNS text LANGUAGE sql AS $$
  SELECT ((SELECT h.rec FROM field_shape.holder h)).payload
$$;
CREATE FUNCTION field_shape.project_nested() RETURNS text LANGUAGE sql AS $$
  SELECT (v.rec).payload FROM (SELECT (SELECT h.rec FROM field_shape.holder h) AS rec) v
$$;
CREATE FUNCTION field_shape.project_coerced() RETURNS text LANGUAGE sql AS $$
  SELECT (v.rec).payload FROM field_shape.holder h, LATERAL (VALUES (1, h.rec), (2, h.plain)) v(n, rec)
  ORDER BY v.n LIMIT 1
$$;
CREATE FUNCTION field_shape.project_unknown() RETURNS text LANGUAGE sql AS $$
  SELECT (v.rec).payload FROM field_shape.holder h, LATERAL (VALUES (1, h.rec), (2, NULL)) v(n, rec)
  ORDER BY v.n LIMIT 1
$$;
CREATE FUNCTION field_shape.project_opaque() RETURNS text LANGUAGE sql AS $$
  SELECT ((SELECT h.rec, z.* FROM field_shape.holder h, field_hidden.empty_row z)).payload
$$;
CREATE VIEW field_shape.projected_view AS
  SELECT ((SELECT v.rec FROM (VALUES (h.rec), (h.rec)) v(rec) LIMIT 1)).payload
  FROM field_shape.holder h;
DO $$ BEGIN
  IF ROW(field_shape.project_values(), field_shape.project_union(), field_shape.project_scalar(),
         field_shape.project_nested(), field_shape.project_coerced(), field_shape.project_unknown(),
         field_shape.project_opaque(),
         (SELECT payload FROM field_shape.projected_view))
     IS DISTINCT FROM ROW('known'::text, 'known'::text, 'known'::text, 'known'::text,
                          'known'::text, 'known'::text, 'known'::text, 'known'::text)
  THEN RAISE EXCEPTION 'native composite projection controls failed'; END IF;
END $$;`); err != nil {
		t.Fatal(err)
	}
	s := read(scan("--schema", "field_shape"))
	objects, columns := map[string]string{}, map[string]string{}
	for _, o := range s.Objects {
		objects[o.ID], _, _ = strings.Cut(o.Name, "(")
	}
	for _, c := range s.Columns {
		columns[c.ID] = objects[c.ObjectID] + "." + c.Name
	}
	want := map[string][]string{
		"named": {"reads pair.payload parsed"}, "positional": {"reads pair.payload parsed"}, "standard": {"reads pair.payload catalog"},
		"multidimensional": {"reads pair.payload parsed"}, "slice_element": {"reads pair.payload parsed"},
		"domain_read": {"reads pair.payload parsed"}, "domain_standard": {"reads pair.payload catalog"}, "array_domain_read": {"reads pair.payload parsed"},
		"index_read":      {"reads holder.ix parsed", "reads pair.payload parsed"},
		"nested_read":     {"reads holder.rec parsed", "reads nested.rec parsed", "reads pair.payload parsed"},
		"nested_standard": {"reads holder.rec catalog", "reads nested.rec catalog", "reads pair.payload catalog"},
		"scalar_array":    nil, "slice_read": nil, "omitted": nil,
		"nested_view":            {"selects holder.rec catalog", "selects pair.payload catalog"},
		"nested_view.payload":    {"selects holder.rec parsed"},
		"project_values":         {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_union":          {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_scalar":         {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_nested":         {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_coerced":        {"reads holder.plain parsed", "reads holder.rec parsed"},
		"project_unknown":        {"reads holder.rec parsed"},
		"project_opaque":         {"reads holder.rec parsed"},
		"projected_view.payload": {"selects holder.rec parsed"},
	}
	got := map[string][]string{}
	for _, e := range s.Relationships {
		source := objects[e.Source]
		if source == "" {
			source = columns[e.Source]
		}
		if _, ok := want[source]; ok && columns[e.Target] != "" {
			got[source] = append(got[source], e.Kind+" "+columns[e.Target]+" "+e.Provenance)
		}
	}
	for source, edges := range want {
		slices.Sort(got[source])
		if !slices.Equal(got[source], edges) {
			t.Errorf("%s field references = %v, want %v", source, got[source], edges)
		}
	}
}
