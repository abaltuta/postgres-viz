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
CREATE FUNCTION field_shape.default_method(field_shape.pair, int DEFAULT 7) RETURNS int LANGUAGE sql RETURN $2;
CREATE FUNCTION field_shape.poly_method(anyelement) RETURNS int LANGUAGE sql AS $$SELECT 8$$;
CREATE FUNCTION field_shape.poly_method(text) RETURNS int LANGUAGE sql RETURN 9;
CREATE FUNCTION field_shape.invoke_methods() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT p.default_method + p.poly_method FROM pair p
$$;
CREATE FUNCTION field_shape.project_positional(field_shape.pair) RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT payload($1)
$$;
CREATE FUNCTION field_shape.project_cast() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT payload(ROW(3,'cast')::pair)
$$;
CREATE FUNCTION field_shape.project_function_subquery() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT payload((SELECT h.plain FROM holder h))
$$;
CREATE FUNCTION field_shape.project_join() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT (plain).payload FROM holder h FULL JOIN holder j USING (plain)
$$;
CREATE FUNCTION field_shape.project_recursive() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  WITH RECURSIVE q(rec,n) AS (SELECT plain,1 FROM holder UNION ALL SELECT rec,n+1 FROM q WHERE n<2)
  SELECT (rec).payload FROM q LIMIT 1
$$;
INSERT INTO field_shape.pair VALUES (4, 'direct');
CREATE FUNCTION field_shape.id(VARIADIC field_shape.pair[]) RETURNS text LANGUAGE sql AS 'SELECT ''method''::text';
CREATE FUNCTION field_shape.variadic_method(VARIADIC field_shape.pair[]) RETURNS text LANGUAGE sql AS 'SELECT ''method''::text';
CREATE FUNCTION field_shape.variadic_call() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT id(p) FROM pair p
$$;
CREATE FUNCTION field_shape.variadic_dot_field() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT p.id FROM pair p
$$;
CREATE FUNCTION field_shape.variadic_dot_method() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT p.variadic_method FROM pair p
$$;
CREATE FUNCTION field_shape.project_greatest() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT (greatest(h.plain, h.plain)).payload FROM holder h
$$;
CREATE FUNCTION field_shape.project_nullif() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT (nullif(h.plain, NULL::pair)).payload FROM holder h
$$;
CREATE FUNCTION field_shape.record_label(anyelement) RETURNS int LANGUAGE sql AS 'SELECT 19';
CREATE FUNCTION field_shape.record_call() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT record_label(q) FROM (SELECT id, payload AS record_label FROM pair) q
$$;
CREATE FUNCTION field_shape.record_method() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  WITH q(k, value) AS (SELECT id, payload FROM pair) SELECT q.record_label FROM q
$$;
CREATE FUNCTION field_shape.record_nested_field() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT (v.rec).value FROM (SELECT q AS rec FROM (SELECT payload AS value FROM pair) q) v
$$;
CREATE FUNCTION field_shape.echo_arg(anyelement) RETURNS anyelement LANGUAGE sql AS 'SELECT $1';
CREATE FUNCTION field_shape.pick_result(field_shape.pair) RETURNS int LANGUAGE sql AS 'SELECT 100';
CREATE FUNCTION field_shape.pick_result(field_shape.pair_domain) RETURNS int LANGUAGE sql AS 'SELECT 200';
CREATE FUNCTION field_shape.polymorphic_field() RETURNS text LANGUAGE sql SET search_path=field_shape AS $$
  SELECT (echo_arg(h.plain)).payload FROM holder h
$$;
CREATE FUNCTION field_shape.polymorphic_pick() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT pick_result(echo_arg(h.rec)) FROM holder h
$$;
CREATE FUNCTION field_shape.record_overload(anyelement) RETURNS int LANGUAGE sql AS 'SELECT 31';
CREATE FUNCTION field_hidden.record_overload(field_hidden.pair) RETURNS int LANGUAGE sql AS 'SELECT 32';
SET check_function_bodies=off;
CREATE FUNCTION field_shape.ambiguous_record_call() RETURNS int LANGUAGE sql SET search_path=field_shape,field_hidden AS $$
  SELECT record_overload(q) FROM (SELECT id, payload FROM pair) q
$$;
RESET check_function_bodies;
CREATE FUNCTION field_shape.payload() RETURNS SETOF text LANGUAGE sql AS 'SELECT ''namesake''::text';
CREATE FUNCTION field_shape.set_method(field_shape.pair) RETURNS SETOF int LANGUAGE sql AS 'SELECT generate_series(1, ($1).id)';
CREATE VIEW field_shape.exists_field AS SELECT EXISTS(SELECT p.payload FROM field_shape.pair p) AS result;
CREATE VIEW field_shape.exists_window AS SELECT EXISTS(SELECT row_number() OVER (ORDER BY p.id) FROM field_shape.pair p) AS result;
CREATE VIEW field_shape.exists_group AS SELECT EXISTS(SELECT p.id FROM field_shape.pair p GROUP BY p.id) AS result;
CREATE VIEW field_shape.exists_group_offset AS SELECT EXISTS(SELECT 1 FROM field_shape.pair p GROUP BY p.id OFFSET 1) AS result;
CREATE VIEW field_shape.exists_set_method AS SELECT EXISTS(SELECT field_shape.set_method(p) FROM field_shape.pair p) AS result;
CREATE TABLE field_shape.base_row(a int, b int);
CREATE TABLE field_hidden.middle_row() INHERITS (field_shape.base_row);
CREATE TABLE field_shape.child_row(extra int) INHERITS (field_hidden.middle_row);
INSERT INTO field_shape.child_row VALUES (11, 12, 13);
CREATE FUNCTION field_shape.b(field_shape.base_row) RETURNS int LANGUAGE sql AS 'SELECT 22';
CREATE FUNCTION field_shape.inherit_method(field_shape.base_row) RETURNS int LANGUAGE sql AS 'SELECT 25';
CREATE FUNCTION field_shape.inherit_call() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT b(c) FROM child_row c
$$;
CREATE FUNCTION field_shape.inherit_dot() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT c.inherit_method FROM child_row c
$$;
CREATE TABLE field_shape.cargo(k int, label int, assigned int);
CREATE TABLE field_shape.parcel(n int);
CREATE TABLE field_shape.package(n int);
CREATE DOMAIN field_shape.cargo_domain AS field_shape.cargo;
CREATE DOMAIN field_shape.parcel_domain AS field_shape.parcel;
INSERT INTO field_shape.cargo VALUES (1, 11, 12);
CREATE FUNCTION field_shape.to_parcel(field_shape.cargo) RETURNS field_shape.parcel LANGUAGE sql IMMUTABLE
  AS 'SELECT ROW(($1).k)::field_shape.parcel';
CREATE FUNCTION field_shape.to_package(field_shape.cargo) RETURNS field_shape.package LANGUAGE sql IMMUTABLE
  AS 'SELECT ROW(($1).k)::field_shape.package';
CREATE CAST (field_shape.cargo AS field_shape.parcel) WITH FUNCTION field_shape.to_parcel(field_shape.cargo) AS IMPLICIT;
CREATE CAST (field_shape.cargo AS field_shape.package) WITH FUNCTION field_shape.to_package(field_shape.cargo) AS ASSIGNMENT;
CREATE FUNCTION field_shape.label(field_shape.parcel) RETURNS int LANGUAGE sql AS 'SELECT 44';
CREATE FUNCTION field_shape.computed(field_shape.parcel) RETURNS int LANGUAGE sql AS 'SELECT 55';
CREATE FUNCTION field_shape.computed(field_shape.package) RETURNS int LANGUAGE sql AS 'SELECT 66';
CREATE FUNCTION field_shape.assigned(field_shape.package) RETURNS int LANGUAGE sql AS 'SELECT 77';
CREATE FUNCTION field_shape.domain_method(field_shape.parcel_domain) RETURNS int LANGUAGE sql AS 'SELECT 88';
CREATE FUNCTION field_shape.domain_method(field_shape.package) RETURNS int LANGUAGE sql AS 'SELECT 99';
CREATE FUNCTION field_shape.implicit_call() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT label(c) FROM cargo c
$$;
CREATE FUNCTION field_shape.implicit_dot() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT c.computed FROM cargo c
$$;
CREATE FUNCTION field_shape.implicit_field() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT c.label FROM cargo c
$$;
CREATE FUNCTION field_shape.assignment_field() RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT assigned(c) FROM cargo c
$$;
CREATE FUNCTION field_shape.implicit_domain(c field_shape.cargo_domain) RETURNS int LANGUAGE sql SET search_path=field_shape AS $$
  SELECT domain_method(c)
$$;
DO $$ BEGIN
  IF ROW(field_shape.project_values(), field_shape.project_union(), field_shape.project_scalar(),
         field_shape.project_nested(), field_shape.project_coerced(), field_shape.project_unknown(),
         field_shape.project_opaque(),
         (SELECT payload FROM field_shape.projected_view))
     IS DISTINCT FROM ROW('known'::text, 'known'::text, 'known'::text, 'known'::text,
                          'known'::text, 'known'::text, 'known'::text, 'known'::text)
  THEN RAISE EXCEPTION 'native composite projection controls failed'; END IF;
  IF ROW(field_shape.invoke_methods(), field_shape.project_positional(ROW(4,'direct')::field_shape.pair),
         field_shape.project_cast(), field_shape.project_function_subquery(), field_shape.project_join(),
         field_shape.project_recursive())
     IS DISTINCT FROM ROW(15, 'direct'::text, 'cast'::text, 'coerced'::text, 'coerced'::text, 'coerced'::text)
  THEN RAISE EXCEPTION 'native composite dispatch controls failed'; END IF;
  IF ROW(field_shape.inherit_call(), field_shape.inherit_dot()) IS DISTINCT FROM ROW(22, 25)
  THEN RAISE EXCEPTION 'native inherited composite dispatch failed'; END IF;
  IF ROW(field_shape.implicit_call(), field_shape.implicit_dot(),
         field_shape.implicit_field(), field_shape.assignment_field(),
         field_shape.implicit_domain(ROW(1,11,12)::field_shape.cargo_domain)) IS DISTINCT FROM ROW(44, 55, 11, 12, 88)
  THEN RAISE EXCEPTION 'native composite cast dispatch failed'; END IF;
  IF ROW(field_shape.variadic_call(), field_shape.variadic_dot_field(), field_shape.variadic_dot_method(),
         field_shape.project_greatest(), field_shape.project_nullif())
     IS DISTINCT FROM ROW('method'::text, 4, 'method'::text, 'coerced'::text, 'coerced'::text)
  THEN RAISE EXCEPTION 'native variadic and composite expression dispatch failed'; END IF;
  IF ROW(field_shape.record_call(), field_shape.record_method(), field_shape.record_nested_field(),
         field_shape.polymorphic_field(), field_shape.polymorphic_pick())
     IS DISTINCT FROM ROW(19, 19, 'direct'::text, 'coerced'::text, 200)
  THEN RAISE EXCEPTION 'native record and polymorphic dispatch failed'; END IF;
  BEGIN
    PERFORM field_shape.ambiguous_record_call();
    RAISE EXCEPTION 'record overload should be ambiguous';
  EXCEPTION WHEN ambiguous_function THEN NULL;
  END;
END $$;`); err != nil {
		t.Fatal(err)
	}
	s := read(scan("--schema", "field_shape"))
	objects, columns, castOverloads := map[string]string{}, map[string]string{}, map[string]string{}
	for _, o := range s.Objects {
		objects[o.ID], _, _ = strings.Cut(o.Name, "(")
		switch objects[o.ID] {
		case "computed", "domain_method", "pick_result":
			castOverloads[o.ID] = o.Name
		}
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
		"nested_view":                {"selects holder.rec catalog", "selects pair.payload catalog"},
		"nested_view.payload":        {"selects holder.rec parsed"},
		"project_values":             {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_union":              {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_scalar":             {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_nested":             {"reads holder.rec parsed", "reads pair.payload parsed"},
		"project_coerced":            {"reads holder.plain parsed", "reads holder.rec parsed"},
		"project_unknown":            {"reads holder.rec parsed"},
		"project_opaque":             {"reads holder.rec parsed"},
		"projected_view.payload":     {"selects holder.rec parsed"},
		"invoke_methods":             {"calls default_method parsed", "calls poly_method parsed", "reads pair.id parsed", "reads pair.payload parsed"},
		"project_positional":         {"reads pair.payload parsed"},
		"project_cast":               {"reads pair.payload parsed"},
		"project_function_subquery":  {"reads holder.plain parsed", "reads pair.payload parsed"},
		"project_join":               {"reads holder.plain parsed", "reads pair.payload parsed"},
		"project_recursive":          {"reads holder.plain parsed", "reads pair.payload parsed"},
		"inherit_call":               {"calls b parsed", "reads child_row.a parsed", "reads child_row.b parsed", "reads child_row.extra parsed"},
		"inherit_dot":                {"calls inherit_method parsed", "reads child_row.a parsed", "reads child_row.b parsed", "reads child_row.extra parsed"},
		"implicit_call":              {"calls label parsed", "reads cargo.assigned parsed", "reads cargo.k parsed", "reads cargo.label parsed"},
		"implicit_dot":               {"calls computed(field_shape.parcel) parsed", "reads cargo.assigned parsed", "reads cargo.k parsed", "reads cargo.label parsed"},
		"implicit_field":             {"reads cargo.label parsed"},
		"assignment_field":           {"reads cargo.assigned parsed"},
		"implicit_domain":            {"calls domain_method(field_shape.parcel_domain) parsed", "reads cargo.assigned parsed", "reads cargo.k parsed", "reads cargo.label parsed"},
		"variadic_call":              {"calls id parsed", "reads pair.id parsed", "reads pair.payload parsed"},
		"variadic_dot_field":         {"reads pair.id parsed"},
		"variadic_dot_method":        {"calls variadic_method parsed", "reads pair.id parsed", "reads pair.payload parsed"},
		"project_greatest":           {"reads holder.plain parsed", "reads pair.payload parsed"},
		"project_nullif":             {"reads holder.plain parsed", "reads pair.payload parsed"},
		"record_call":                {"calls record_label parsed", "reads pair.id parsed", "reads pair.payload parsed"},
		"record_method":              {"calls record_label parsed", "reads pair.id parsed", "reads pair.payload parsed"},
		"record_nested_field":        {"reads pair.payload parsed"},
		"polymorphic_field":          {"calls echo_arg parsed", "reads holder.plain parsed", "reads pair.payload parsed"},
		"polymorphic_pick":           {"calls echo_arg parsed", "calls pick_result(field_shape.pair_domain) parsed", "reads holder.rec parsed"},
		"ambiguous_record_call":      {"reads pair.id parsed", "reads pair.payload parsed"},
		"exists_field.result":        nil,
		"exists_window.result":       nil,
		"exists_group.result":        nil,
		"exists_group_offset.result": {"selects pair.id parsed"},
		"exists_set_method.result":   {"selects pair.id parsed", "selects pair.payload parsed"},
	}
	got := map[string][]string{}
	for _, e := range s.Relationships {
		source := objects[e.Source]
		if source == "" {
			source = columns[e.Source]
		}
		target := columns[e.Target]
		if e.Kind == "calls" {
			target = objects[e.Target]
			if overload := castOverloads[e.Target]; overload != "" {
				target = overload
			}
		}
		if _, ok := want[source]; ok && target != "" {
			got[source] = append(got[source], e.Kind+" "+target+" "+e.Provenance)
		}
	}
	for source, edges := range want {
		slices.Sort(got[source])
		if !slices.Equal(got[source], edges) {
			t.Errorf("%s field references = %v, want %v", source, got[source], edges)
		}
	}
}
