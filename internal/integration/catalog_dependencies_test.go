package integration

import (
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseCatalogDependencies(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	_, err := db.Exec(t.Context(), `CREATE SCHEMA dep;
CREATE SCHEMA shadow;
CREATE TABLE public.shared (id int);
CREATE TABLE shadow.shared (id int);
CREATE TABLE dep.shared (id int);
CREATE FUNCTION dep.update_visible() RETURNS int LANGUAGE sql BEGIN ATOMIC
 UPDATE public.shared SET id=99; SELECT id FROM dep.shared; END;
CREATE FUNCTION dep.read_twins() RETURNS int LANGUAGE sql
 RETURN (SELECT max(id) FROM public.shared)+(SELECT max(id) FROM dep.shared);
CREATE FUNCTION dep.read_visible() RETURNS int LANGUAGE sql RETURN (SELECT max(id) FROM public.shared);
CREATE VIEW dep.builtin_series AS SELECT n FROM dep.shared, pg_catalog.generate_series(id,id+1) s(n);
CREATE FUNCTION shadow.generate_series(text,text) RETURNS SETOF int LANGUAGE sql AS $$ SELECT 1 $$;
CREATE VIEW dep.custom_series AS SELECT n FROM dep.shared, shadow.generate_series(id::text,id::text) s(n);
CREATE VIEW dep.series_with_handle AS SELECT n, 'shadow.generate_series(text,text)'::regprocedure AS handle
 FROM dep.shared, generate_series(id,id+1) s(n);
CREATE VIEW dep.shared_id AS SELECT id FROM public.shared;
CREATE TABLE dep.items (id int, payload text);
CREATE TABLE dep.part (id int, payload text) PARTITION BY RANGE (id);
CREATE TABLE dep.part1 PARTITION OF dep.part FOR VALUES FROM (1) TO (100);
CREATE FUNCTION dep.run() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE FUNCTION shadow.active(i int) RETURNS boolean LANGUAGE sql AS $$ SELECT i>0 $$;
CREATE TRIGGER check_call AFTER UPDATE ON dep.part FOR EACH ROW
 WHEN (shadow.active(NEW.id)) EXECUTE FUNCTION dep.run();
CREATE TRIGGER check_row AFTER UPDATE ON dep.items FOR EACH ROW
 WHEN (OLD IS DISTINCT FROM NEW) EXECUTE FUNCTION dep.run();
CREATE TRIGGER check_field AFTER UPDATE ON dep.items FOR EACH ROW
 WHEN ((NEW).id > 0) EXECUTE FUNCTION dep.run();
CREATE TRIGGER check_const AFTER UPDATE ON dep.items FOR EACH ROW
 WHEN ('NEW' = 'NEW') EXECUTE FUNCTION dep.run();
CREATE TABLE dep.covered (id int, code text, payload text,
 CONSTRAINT pk PRIMARY KEY(id) INCLUDE(payload), CONSTRAINT uq UNIQUE(code) INCLUDE(payload));
CREATE TABLE dep.ref (id int, other text, CONSTRAINT fk FOREIGN KEY(id) REFERENCES dep.covered(id));
CREATE VIEW dep.system_id AS SELECT ctid FROM dep.items;
CREATE VIEW dep.mixed_id AS SELECT ctid,id FROM dep.items;
CREATE POLICY sys_policy ON dep.items USING (tableoid > 0);
CREATE POLICY whole_policy ON dep.items USING (row_to_json(items) IS NOT NULL);
CREATE POLICY check_whole ON dep.items WITH CHECK (row_to_json(items) IS NOT NULL);
CREATE POLICY shadow_policy ON dep.items USING (EXISTS (SELECT 1 FROM (VALUES (7)) AS items(x) WHERE row_to_json(items) IS NOT NULL));
CREATE POLICY field_policy ON dep.items USING (to_json((items).payload) IS NOT NULL);
CREATE POLICY constant_policy ON dep.items USING (true);
CREATE FUNCTION shadow.int_eq(integer,integer) RETURNS boolean IMMUTABLE LANGUAGE sql RETURN $1=$2;
CREATE OPERATOR shadow.=== (FUNCTION=shadow.int_eq, LEFTARG=integer, RIGHTARG=integer);
CREATE FUNCTION shadow.marker() RETURNS integer IMMUTABLE LANGUAGE sql RETURN 42;
CREATE FUNCTION shadow.marker(text) RETURNS integer IMMUTABLE LANGUAGE sql RETURN 43;
CREATE FUNCTION shadow.named_marker() RETURNS integer IMMUTABLE LANGUAGE sql RETURN 44;
CREATE VIEW dep.routine_handle AS SELECT 'shadow.marker()'::regprocedure AS handle;
CREATE MATERIALIZED VIEW dep.mixed_handles AS SELECT
 'shadow.marker()'::regprocedure AS handle, shadow.marker() AS called,
 'shadow.marker(text)'::regprocedure AS other_handle,
 'shadow.int_eq(integer,integer)'::regprocedure AS operator_handle,
 1 OPERATOR(shadow.===) 2 AS operator_call;
CREATE TABLE dep.handle_defaults (h regprocedure DEFAULT 'shadow.marker(text)'::regprocedure,
 v integer DEFAULT shadow.marker('text'::text));
CREATE FUNCTION dep.routine_default(h regproc DEFAULT 'shadow.named_marker'::regproc)
 RETURNS regproc LANGUAGE sql AS $$ SELECT $1 $$;
CREATE FUNCTION dep.routine_body(h regprocedure DEFAULT 'shadow.marker()'::regprocedure)
 RETURNS integer LANGUAGE sql RETURN shadow.marker();
CREATE FUNCTION dep.routine_body_only() RETURNS regprocedure LANGUAGE sql
 RETURN 'shadow.marker(text)'::regprocedure;
CREATE POLICY op_policy ON dep.items USING (id OPERATOR(shadow.===) 1);
CREATE VIEW dep.op_view AS SELECT id OPERATOR(shadow.===) 1 FROM dep.items;
CREATE FUNCTION dep.op_sql() RETURNS boolean LANGUAGE sql RETURN 1 OPERATOR(shadow.===) 2;
CREATE OPERATOR shadow.## (FUNCTION=shadow.int_eq, LEFTARG=integer, RIGHTARG=integer);
CREATE VIEW dep.operator_handle AS SELECT 'shadow.===(integer,integer)'::regoperator AS handle;
CREATE VIEW dep.mixed_operator_handle AS SELECT 'shadow.==='::regoper AS handle, 1 OPERATOR(shadow.===) 2 AS invoked;
CREATE VIEW dep.shared_operator_impl AS SELECT 'shadow.==='::regoper AS handle, 1 OPERATOR(shadow.##) 2 AS invoked;
CREATE VIEW dep.array_operator_handle AS SELECT 'shadow.==='::regoper AS handle, 1 OPERATOR(shadow.===) ANY (ARRAY[1,2]) AS invoked;
CREATE TABLE dep.operator_defaults (h regoperator DEFAULT 'shadow.===(integer,integer)'::regoperator,
 v boolean DEFAULT 1 OPERATOR(shadow.===) 2);
CREATE FUNCTION dep.operator_default(h regoperator DEFAULT 'shadow.===(integer,integer)'::regoperator)
 RETURNS regoperator LANGUAGE sql AS $$ SELECT $1 $$;
CREATE FUNCTION dep.operator_body() RETURNS regoper LANGUAGE sql RETURN 'shadow.==='::regoper;
CREATE FUNCTION shadow.ranger(int,int) RETURNS int4range IMMUTABLE LANGUAGE sql RETURN int4range($1,$2);
CREATE TABLE dep.ranges (id int, v int, CONSTRAINT span EXCLUDE USING gist (shadow.ranger(id,v) WITH &&));
CREATE TABLE dep.covered_ranges (span int4range, payload text,
 CONSTRAINT disjoint EXCLUDE USING gist (span WITH &&) INCLUDE (payload));
CREATE FUNCTION dep.skip_overlap() RETURNS void LANGUAGE sql AS $$
 INSERT INTO dep.ranges VALUES (2,3) ON CONFLICT ON CONSTRAINT span DO NOTHING
$$;
CREATE FUNCTION dep.skip_covered_overlap() RETURNS void LANGUAGE sql AS $$
 INSERT INTO dep.covered_ranges VALUES ('[2,3)', 'ignored') ON CONFLICT ON CONSTRAINT disjoint DO NOTHING
$$;
INSERT INTO dep.ranges VALUES (1,5);
INSERT INTO dep.covered_ranges VALUES ('[1,5)', 'initial');
CREATE TABLE dep.field_source (id int, payload int);
CREATE TABLE dep.field_holder (rec dep.field_source);
CREATE INDEX composite_key ON dep.field_holder (((rec).payload));
ALTER TABLE dep.field_holder ADD CONSTRAINT composite_check CHECK ((rec).payload >= 0);
ALTER TABLE dep.field_holder ADD CONSTRAINT check_relation_handles CHECK (
 (rec).payload >= 0 AND 'dep.field_source'::regclass <> 'dep.items'::regclass
 AND 'dep.field_holder'::regclass <> 'dep.items'::regclass);
ALTER TABLE dep.field_holder ADD CONSTRAINT check_relation_only CHECK (
 'dep.field_source'::regclass <> 'dep.items'::regclass);
CREATE TRIGGER composite_when BEFORE UPDATE ON dep.field_holder FOR EACH ROW
 WHEN ((NEW.rec).payload >= 0) EXECUTE FUNCTION dep.run();
CREATE INDEX partial_key ON dep.items(id) WHERE id>0;
CREATE INDEX repeated_key ON dep.items(id,id);
CREATE INDEX repeated_partial ON dep.items(id,id) WHERE id>0;
CREATE INDEX covering ON dep.items(id) INCLUDE(payload);
CREATE INDEX mixed ON dep.items(id,(id+1)) INCLUDE(payload) WHERE id>0 AND payload<>'';
CREATE TABLE dep.row_inputs (id int, retired text, payload text, spare text);
ALTER TABLE dep.row_inputs DROP COLUMN retired;
ALTER TABLE dep.row_inputs
 ADD CONSTRAINT constant_check CHECK (true),
 ADD CONSTRAINT whole_check CHECK (hash_record(row_inputs) IS NOT NULL),
 ADD CONSTRAINT mixed_check CHECK (id > 0 OR hash_record(row_inputs) IS NOT NULL),
 ADD CONSTRAINT field_check CHECK ((row_inputs).payload <> '');
CREATE INDEX whole_key ON dep.row_inputs ((hash_record(row_inputs)));
CREATE INDEX whole_predicate ON dep.row_inputs (id) INCLUDE (payload) WHERE hash_record(row_inputs) > 0;
CREATE INDEX whole_mixed ON dep.row_inputs ((id + hash_record(row_inputs)));
CREATE INDEX scalar_expression ON dep.row_inputs ((length((row_inputs.*).payload)));
CREATE INDEX constant_expression ON dep.row_inputs ((length('row_inputs.*')));
CREATE TABLE dep.column_shadow (id int, column_shadow text);
CREATE INDEX shadowed_row_name ON dep.column_shadow ((length(column_shadow)));
CREATE FUNCTION shadow.leaf() RETURNS int LANGUAGE sql RETURN 3;
CREATE FUNCTION shadow.argument_default(v int DEFAULT shadow.leaf()) RETURNS int LANGUAGE sql AS $$ SELECT $1 $$;
CREATE FUNCTION dep.default_sql(v int DEFAULT shadow.argument_default()) RETURNS int LANGUAGE sql AS $$ SELECT $1 $$;
CREATE FUNCTION dep.default_pl(v int DEFAULT shadow.argument_default()) RETURNS int LANGUAGE plpgsql AS $$ BEGIN RETURN v; END $$;
CREATE FUNCTION dep.default_body(v int DEFAULT shadow.argument_default()) RETURNS int LANGUAGE sql RETURN v;
CREATE FUNCTION dep.default_relation_sql(v regclass DEFAULT 'dep.items'::regclass) RETURNS regclass LANGUAGE sql AS $$ SELECT $1 $$;
CREATE FUNCTION dep.default_relation_body(v regclass DEFAULT 'dep.items'::regclass) RETURNS regclass LANGUAGE sql RETURN v;
CREATE FUNCTION dep.lower(text) RETURNS text LANGUAGE sql RETURN 'local';
CREATE FUNCTION dep.lower(integer) RETURNS text LANGUAGE sql RETURN 'integer';
CREATE AGGREGATE dep.mix(integer) (SFUNC=int4pl, STYPE=integer, INITCOND='0');
CREATE FUNCTION dep.mix(text) RETURNS integer LANGUAGE sql RETURN 9;
CREATE FUNCTION dep.agg() RETURNS integer LANGUAGE sql AS $$ SELECT dep.mix(7) FROM (VALUES(1),(2)) s(v) $$;
CREATE FUNCTION dep.scalar() RETURNS integer LANGUAGE sql AS $$ SELECT dep.mix('x'::text) $$;
CREATE FUNCTION dep.uncertain(i int) RETURNS integer LANGUAGE sql AS $$ SELECT dep.mix(i) $$;
CREATE FUNCTION dep.over(integer) RETURNS integer LANGUAGE sql RETURN 1;
CREATE FUNCTION dep.over(text) RETURNS integer LANGUAGE sql RETURN 2;
CREATE FUNCTION dep.typed_calls() RETURNS integer LANGUAGE sql RETURN dep.over(7) + dep.over('x'::text);
CREATE FUNCTION dep.mixed_calls() RETURNS integer LANGUAGE sql RETURN dep.mix(7) + dep.mix('x'::text);
CREATE FUNCTION public.bare_pick(integer) RETURNS integer LANGUAGE sql RETURN 3;
CREATE AGGREGATE dep.bare_pick(integer) (SFUNC=int4pl, STYPE=integer, INITCOND='0');
CREATE FUNCTION dep.visible_call() RETURNS integer LANGUAGE sql RETURN public.bare_pick(7);
CREATE TABLE dep.bindings (sqlstate text, sqlerrm text, item int, n int, "a.b" int);
INSERT INTO dep.bindings VALUES ('from_table','after',42,43,31);
CREATE FUNCTION dep.lexical_bindings() RETURNS text LANGUAGE plpgsql AS $$
DECLARE c CURSOR(n int) FOR SELECT n AS v; result text;
BEGIN
  BEGIN
    SELECT sqlstate INTO result FROM dep.bindings;
    RAISE EXCEPTION 'fixture';
  EXCEPTION WHEN others THEN result := result || SQLSTATE;
  END;
  FOR item IN c(7) LOOP result := result || item.v; END LOOP;
  RETURN result || (SELECT sqlerrm || item || n FROM dep.bindings);
END $$;
CREATE FUNCTION dep.dotted_assignment() RETURNS integer LANGUAGE plpgsql AS $$
DECLARE "r.dot" dep.bindings%ROWTYPE;
BEGIN "r.dot"."a.b" := (SELECT "a.b" FROM dep.bindings); RETURN "r.dot"."a.b" + 1; END $$;
CREATE FUNCTION dep.implicit_lower() RETURNS text LANGUAGE sql SET search_path=dep AS $$ SELECT lower('X'::text) $$;
CREATE FUNCTION dep.explicit_lower() RETURNS text LANGUAGE sql SET search_path=dep,pg_catalog AS $$ SELECT lower('X'::text) $$;
CREATE FUNCTION dep.integer_lower() RETURNS text LANGUAGE sql SET search_path=pg_catalog,dep AS $$ SELECT lower(3) $$;
CREATE FUNCTION dep.catalog_first() RETURNS int LANGUAGE sql SET search_path=pg_catalog,dep,shadow AS $$ SELECT argument_default(id) FROM items LIMIT 1 $$;
CREATE TABLE dep.pg_class(relname name);
CREATE FUNCTION dep.user_class() RETURNS name LANGUAGE sql SET search_path=dep,pg_catalog AS $$ SELECT relname FROM pg_class LIMIT 1 $$;
CREATE FUNCTION dep.builtin_class() RETURNS name LANGUAGE sql SET search_path=dep AS $$ SELECT relname FROM pg_class LIMIT 1 $$;
CREATE FUNCTION dep.caller_class() RETURNS name LANGUAGE sql AS $$ SELECT relname FROM pg_class LIMIT 1 $$;
CREATE FUNCTION dep.caller_lower() RETURNS text LANGUAGE sql AS $$ SELECT lower('X'::text) $$;
CREATE FUNCTION dep.unscanned_first() RETURNS int LANGUAGE sql SET search_path=shadow,pg_catalog,dep AS $$ SELECT id FROM items LIMIT 1 $$;
CREATE FUNCTION dep.update_sys() RETURNS oid LANGUAGE SQL AS $$
 UPDATE dep.items SET payload='changed' WHERE id=1 RETURNING items.tableoid
$$;
CREATE FUNCTION dep.delete_sys(t tid) RETURNS int LANGUAGE SQL AS $$
 DELETE FROM dep.items WHERE ctid=t RETURNING 1
$$;
CREATE VIEW dep.index_handle AS SELECT 'dep.partial_key'::regclass AS target, id FROM dep.items;
CREATE TABLE dep.index_handle_defaults (target regclass DEFAULT 'dep.partial_key'::regclass);
CREATE FUNCTION dep.index_handle_default(target regclass DEFAULT 'dep.partial_key'::regclass)
 RETURNS regclass LANGUAGE sql AS $$ SELECT $1 $$;
CREATE VIEW dep.backing_index_handle AS SELECT 'dep.pk'::regclass AS target;
CREATE FUNCTION dep.sys_fn() RETURNS tid LANGUAGE SQL RETURN (SELECT ctid FROM dep.items LIMIT 1);`)
	if err != nil {
		t.Fatal(err)
	}
	database := pgx.Identifier{db.Config().Database}.Sanitize()
	var superuser bool
	if err := db.QueryRow(t.Context(), "SELECT rolsuper FROM pg_roles WHERE rolname=current_user").Scan(&superuser); err != nil {
		t.Fatal(err)
	}
	if superuser {
		_, err := db.Exec(t.Context(), `CREATE FUNCTION shadow.planner(internal) RETURNS internal LANGUAGE internal AS 'generate_series_int4_support';
ALTER FUNCTION dep.default_sql(integer) SUPPORT shadow.planner;
CREATE FUNCTION shadow.int_lt(integer,integer) RETURNS boolean IMMUTABLE LANGUAGE sql RETURN $1<$2;
CREATE OPERATOR shadow.##< (FUNCTION=shadow.int_lt, LEFTARG=integer, RIGHTARG=integer);
CREATE OPERATOR CLASS shadow.int_order FOR TYPE integer USING btree AS
 OPERATOR 1 shadow.##< (integer,integer), OPERATOR 3 pg_catalog.= (integer,integer),
 FUNCTION 1 pg_catalog.btint4cmp(integer,integer);
CREATE VIEW dep.row_operator_handle AS SELECT 'shadow.##<'::regoper AS handle,
 ROW(1,2) OPERATOR(shadow.##<) ROW(2,3) AS invoked;
CREATE VIEW dep.sort_operator_handle AS SELECT 'shadow.##<'::regoper AS handle, n
 FROM (VALUES (1), (2)) s(n) ORDER BY n USING OPERATOR(shadow.##<);`)
		if err != nil {
			t.Fatal(err)
		}
	}
	if _, err := db.Exec(t.Context(), "ALTER DATABASE "+database+" SET search_path = public, shadow"); err != nil {
		t.Fatal(err)
	}
	defer func() {
		if _, err := db.Exec(t.Context(), "ALTER DATABASE "+database+" RESET search_path"); err != nil {
			t.Error(err)
		}
	}()
	full := read(scan())
	scoped := read(scan("--schema", "dep"))
	shadow := read(scan("--schema", "dep", "--schema", "shadow"))
	excluded := read(scan("--schema", "dep", "--exclude-schema", "shadow"))
	type edge struct{ source, kind, target, origin string }
	edges := func(s *snapshot.Snapshot) map[edge]bool {
		names := map[string]string{}
		for _, o := range s.Objects {
			names[o.ID] = o.Schema + "." + o.Name
		}
		for _, o := range s.Objects {
			if o.ParentID != "" {
				names[o.ID] = names[o.ParentID] + "." + o.Name
			}
		}
		for _, c := range s.Columns {
			names[c.ID] = names[c.ObjectID] + "." + c.Name
		}
		out := map[edge]bool{}
		for _, e := range s.Relationships {
			out[edge{names[e.Source], e.Kind, names[e.Target], e.Provenance}] = true
		}
		return out
	}
	has := func(t *testing.T, got map[edge]bool, e edge, want bool) {
		t.Helper()
		if got[e] != want {
			t.Errorf("edge %+v present=%v, want %v", e, got[e], want)
		}
	}
	t.Run("view_search_path", func(t *testing.T) {
		has(t, edges(full), edge{"dep.shared_id.id", "selects", "public.shared.id", "parsed"}, true)
		has(t, edges(shadow), edge{"dep.shared_id", "selects", "shadow.shared.id", "parsed"}, false)
		for _, o := range full.Objects {
			if o.Schema == "dep" && o.Name == "shared_id" {
				for _, d := range full.Diagnostics.Unresolved {
					if d.OwnerID == o.ID {
						t.Errorf("unexpected full-scan view diagnostic: %+v", d)
					}
				}
			}
		}
	})
	t.Run("sql_body_visible_twins", func(t *testing.T) {
		all, selected := edges(full), edges(scoped)
		has(t, selected, edge{"dep.update_visible()", "updates", "dep.shared.id", "catalog"}, false)
		has(t, selected, edge{"dep.update_visible()", "reads", "dep.shared.id", "catalog"}, true)
		has(t, all, edge{"dep.update_visible()", "updates", "public.shared.id", "catalog"}, true)
		has(t, all, edge{"dep.read_twins()", "reads", "dep.shared.id", "catalog"}, true)
		has(t, all, edge{"dep.read_twins()", "reads", "public.shared.id", "catalog"}, true)
		has(t, all, edge{"dep.read_visible()", "reads", "public.shared.id", "catalog"}, true)
	})
	t.Run("series_range_lineage", func(t *testing.T) {
		selected := edges(scoped)
		has(t, selected, edge{"dep.builtin_series.n", "selects", "dep.shared.id", "parsed"}, true)
		has(t, selected, edge{"dep.custom_series.n", "selects", "dep.shared.id", "parsed"}, false)
		has(t, selected, edge{"dep.series_with_handle.n", "selects", "dep.shared.id", "parsed"}, true)
	})
	got := edges(scoped)
	t.Run("pl_scopes", func(t *testing.T) {
		var value string
		var number int
		if err := db.QueryRow(t.Context(), "SELECT dep.lexical_bindings(), dep.dotted_assignment()").Scan(&value, &number); err != nil || value != "from_tableP00017after4243" || number != 32 {
			t.Fatalf("PL results %q, %d, error %v", value, number, err)
		}
		for _, name := range []string{"sqlstate", "sqlerrm", "item", "n"} {
			has(t, got, edge{"dep.lexical_bindings()", "reads", "dep.bindings." + name, "parsed"}, true)
		}
		has(t, got, edge{"dep.dotted_assignment()", "reads", "dep.bindings.a.b", "parsed"}, true)
	})
	t.Run("competing_calls", func(t *testing.T) {
		var sum int
		if err := db.QueryRow(t.Context(), "SELECT dep.agg()").Scan(&sum); err != nil || sum != 14 {
			t.Fatalf("aggregate result %v, error %v", sum, err)
		}
		for _, caller := range []string{"agg()", "uncertain(i integer)", "scalar()"} {
			has(t, got, edge{"dep." + caller, "calls", "dep.mix(text)", "parsed"}, caller == "scalar()")
		}
		names := map[string]string{}
		for _, o := range scoped.Objects {
			names[o.ID] = o.Schema + "." + o.Name
		}
		for _, e := range scoped.Relationships {
			caller := names[e.Source]
			if (caller != "dep.typed_calls()" && caller != "dep.mixed_calls()" && caller != "dep.visible_call()") || e.Kind != "calls" {
				continue
			}
			var sql string
			for _, d := range scoped.Definitions {
				if d.OwnerID == e.Source {
					sql = d.SQL
				}
			}
			var suffix []string
			for _, ev := range scoped.Evidence {
				if ev.RelationshipID == e.ID && ev.End != nil {
					suffix = append(suffix, sql[*ev.End:])
				}
			}
			arg := "(7)"
			if strings.Contains(names[e.Target], "(text)") {
				arg = "('x'::text)"
			}
			if len(suffix) != 1 || !strings.HasPrefix(suffix[0], arg) {
				t.Errorf("%s to %s evidence tails %q, want %q", caller, names[e.Target], suffix, arg)
			}
		}
		for _, target := range []string{"dep.over(integer)", "dep.over(text)"} {
			has(t, got, edge{"dep.typed_calls()", "calls", target, "catalog"}, true)
		}
		has(t, got, edge{"dep.mixed_calls()", "calls", "dep.mix(text)", "catalog"}, true)
		has(t, got, edge{"dep.visible_call()", "calls", "public.bare_pick(integer)", "catalog"}, true)
	})
	t.Run("catalog_path", func(t *testing.T) {
		all := edges(full)
		for _, owner := range []string{"implicit_lower", "explicit_lower", "integer_lower"} {
			for _, signature := range []string{"text", "integer"} {
				want := owner == "explicit_lower" && signature == "text" || owner == "integer_lower" && signature == "integer"
				has(t, all, edge{"dep." + owner + "()", "calls", "dep.lower(" + signature + ")", "parsed"}, want)
			}
		}
		has(t, all, edge{"dep.catalog_first()", "reads", "dep.items.id", "parsed"}, true)
		has(t, all, edge{"dep.catalog_first()", "calls", "shadow.argument_default(v integer)", "parsed"}, true)
		for _, owner := range []string{"user_class", "builtin_class", "caller_class"} {
			has(t, all, edge{"dep." + owner + "()", "reads", "dep.pg_class.relname", "parsed"}, owner == "user_class")
		}
		has(t, all, edge{"dep.caller_lower()", "calls", "dep.lower(text)", "parsed"}, false)
		has(t, got, edge{"dep.unscanned_first()", "reads", "dep.items.id", "parsed"}, false)
	})
	t.Run("operator_calls", func(t *testing.T) {
		for _, owner := range []string{"dep.items.op_policy", "dep.op_view", "dep.op_sql()"} {
			has(t, got, edge{owner, "calls", "shadow.int_eq(integer, integer)", "catalog"}, true)
		}
	})
	t.Run("routine_handles", func(t *testing.T) {
		for _, tc := range []struct {
			owner, target, callKind string
			dependency, call        bool
		}{
			{"dep.series_with_handle", "shadow.generate_series(text, text)", "calls", true, false},
			{"dep.routine_handle", "shadow.marker()", "calls", true, false},
			{"dep.mixed_handles", "shadow.marker()", "calls", true, true},
			{"dep.mixed_handles", "shadow.marker(text)", "calls", true, false},
			{"dep.mixed_handles", "shadow.int_eq(integer, integer)", "calls", true, true},
			{"dep.handle_defaults.h", "shadow.marker(text)", "default", true, false},
			{"dep.handle_defaults.v", "shadow.marker(text)", "default", false, true},
			{"dep.routine_default(h regproc)", "shadow.named_marker()", "calls", true, false},
			{"dep.routine_body(h regprocedure)", "shadow.marker()", "calls", true, true},
			{"dep.routine_body_only()", "shadow.marker(text)", "calls", true, false},
		} {
			has(t, got, edge{tc.owner, "depends-on", tc.target, "catalog"}, tc.dependency)
			has(t, got, edge{tc.owner, tc.callKind, tc.target, "catalog"}, tc.call)
			has(t, got, edge{tc.owner, tc.callKind, tc.target, "parsed"}, false)
		}
	})
	t.Run("operator_handles", func(t *testing.T) {
		const equal = "shadow.int_eq(integer, integer)"
		for _, tc := range []struct {
			owner, callKind  string
			dependency, call bool
		}{
			{"dep.operator_handle", "calls", true, false},
			{"dep.mixed_operator_handle", "calls", true, true},
			{"dep.shared_operator_impl", "calls", true, true},
			{"dep.array_operator_handle", "calls", true, true},
			{"dep.operator_defaults.h", "default", true, false},
			{"dep.operator_defaults.v", "default", false, true},
			{"dep.operator_default(h regoperator)", "calls", true, false},
			{"dep.operator_body()", "calls", true, false},
		} {
			has(t, got, edge{tc.owner, "depends-on", equal, "catalog"}, tc.dependency)
			has(t, got, edge{tc.owner, tc.callKind, equal, "catalog"}, tc.call)
			has(t, got, edge{tc.owner, tc.callKind, equal, "parsed"}, false)
		}
		if superuser {
			for _, owner := range []string{"dep.row_operator_handle", "dep.sort_operator_handle"} {
				has(t, got, edge{owner, "depends-on", "shadow.int_lt(integer, integer)", "catalog"}, true)
				has(t, got, edge{owner, "calls", "shadow.int_lt(integer, integer)", "catalog"}, true)
			}
		}
	})
	t.Run("exclusion_index", func(t *testing.T) {
		owner := "dep.ranges.span"
		for _, col := range []string{"id", "v"} {
			has(t, got, edge{owner, "reads", "dep.ranges." + col, "catalog"}, true)
		}
		has(t, got, edge{owner, "calls", "shadow.ranger(integer, integer)", "catalog"}, true)
	})
	t.Run("named_exclusion_keys", func(t *testing.T) {
		if _, err := db.Exec(t.Context(), "SELECT dep.skip_overlap(), dep.skip_covered_overlap()"); err != nil {
			t.Fatal(err)
		}
		var expressions, covering int
		err := db.QueryRow(t.Context(), "SELECT (SELECT count(*) FROM dep.ranges), (SELECT count(*) FROM dep.covered_ranges)").Scan(&expressions, &covering)
		if err != nil || expressions != 1 || covering != 1 {
			t.Fatalf("exclusion conflicts left %d expression rows and %d covering rows, error %v", expressions, covering, err)
		}
		for _, col := range []string{"id", "v"} {
			has(t, got, edge{"dep.skip_overlap()", "reads", "dep.ranges." + col, "parsed"}, true)
		}
		has(t, got, edge{"dep.skip_covered_overlap()", "reads", "dep.covered_ranges.span", "parsed"}, true)
		has(t, got, edge{"dep.skip_covered_overlap()", "reads", "dep.covered_ranges.payload", "parsed"}, false)
	})
	t.Run("external_composite_fields", func(t *testing.T) {
		for _, name := range []string{"composite_key", "composite_check", "composite_when"} {
			owner := "dep.field_holder." + name
			has(t, got, edge{owner, "reads", "dep.field_source.payload", "catalog"}, true)
			has(t, got, edge{owner, "reads", "dep.field_source.id", "catalog"}, false)
		}
	})
	t.Run("check_relation_handles", func(t *testing.T) {
		const owner = "dep.field_holder.check_relation_handles"
		has(t, got, edge{"dep.field_holder.check_relation_only", "depends-on", "dep.field_source", "catalog"}, true)
		has(t, got, edge{"dep.field_holder.check_relation_only", "constrains", "dep.field_holder.rec", "catalog"}, false)
		has(t, got, edge{owner, "depends-on", "dep.items", "catalog"}, true)
		has(t, got, edge{owner, "depends-on", "dep.field_holder", "catalog"}, false)
		has(t, got, edge{owner, "constrains", "dep.field_holder.rec", "catalog"}, true)
		has(t, got, edge{owner, "reads", "dep.field_source.payload", "catalog"}, true)
		has(t, got, edge{owner, "reads", "dep.items", "catalog"}, false)
	})
	t.Run("index_expressions", func(t *testing.T) {
		for _, name := range []string{"partial_key", "repeated_key", "repeated_partial", "covering", "mixed"} {
			owner := "dep.items." + name
			has(t, got, edge{owner, "indexes", "dep.items.id", "catalog"}, true)
			has(t, got, edge{owner, "reads", "dep.items.id", "catalog"}, name == "partial_key" || name == "repeated_partial" || name == "mixed")
			has(t, got, edge{owner, "depends-on", "dep.items.payload", "catalog"}, name == "covering" || name == "mixed")
			has(t, got, edge{owner, "reads", "dep.items.payload", "catalog"}, name == "mixed")
		}
	})
	t.Run("whole_row_checks", func(t *testing.T) {
		for _, name := range []string{"constant_check", "whole_check", "mixed_check", "field_check"} {
			for _, col := range []string{"id", "payload", "spare", "retired"} {
				want := col != "retired" && (name == "whole_check" || name == "mixed_check" || name == "field_check" && col == "payload")
				has(t, got, edge{"dep.row_inputs." + name, "constrains", "dep.row_inputs." + col, "catalog"}, want)
			}
		}
	})
	t.Run("whole_row_indexes", func(t *testing.T) {
		for _, name := range []string{"whole_key", "whole_predicate", "whole_mixed", "scalar_expression", "constant_expression"} {
			for _, col := range []string{"id", "payload", "spare", "retired"} {
				want := col != "retired" && (name == "whole_key" || name == "whole_predicate" || name == "whole_mixed" && col != "id")
				has(t, got, edge{"dep.row_inputs." + name, "reads", "dep.row_inputs." + col, "parsed"}, want)
			}
		}
		has(t, got, edge{"dep.row_inputs.whole_mixed", "reads", "dep.row_inputs.id", "catalog"}, true)
		has(t, got, edge{"dep.row_inputs.whole_predicate", "indexes", "dep.row_inputs.id", "catalog"}, true)
		has(t, got, edge{"dep.row_inputs.whole_predicate", "depends-on", "dep.row_inputs.payload", "catalog"}, true)
		has(t, got, edge{"dep.row_inputs.scalar_expression", "reads", "dep.row_inputs.payload", "catalog"}, true)
		has(t, got, edge{"dep.column_shadow.shadowed_row_name", "reads", "dep.column_shadow.column_shadow", "catalog"}, true)
		has(t, got, edge{"dep.column_shadow.shadowed_row_name", "reads", "dep.column_shadow.id", "parsed"}, false)
	})
	t.Run("whole_policy_rows", func(t *testing.T) {
		for _, name := range []string{"whole_policy", "check_whole", "shadow_policy", "field_policy", "constant_policy"} {
			for _, col := range []string{"id", "payload"} {
				has(t, got, edge{"dep.items." + name, "reads", "dep.items." + col, "parsed"}, name == "whole_policy" || name == "check_whole")
			}
		}
		has(t, got, edge{"dep.items.field_policy", "reads", "dep.items.payload", "catalog"}, true)
	})
	t.Run("default_calls", func(t *testing.T) {
		for _, caller := range []string{"default_sql", "default_pl", "default_body"} {
			owner := "dep." + caller + "(v integer)"
			has(t, got, edge{owner, "calls", "shadow.argument_default(v integer)", "catalog"}, true)
			has(t, edges(full), edge{owner, "calls", "shadow.planner(internal)", "catalog"}, false)
		}
		has(t, got, edge{"shadow.argument_default(v integer)", "calls", "shadow.leaf()", "catalog"}, true)
	})
	t.Run("default_relation", func(t *testing.T) {
		var sql, body bool
		if err := db.QueryRow(t.Context(), `SELECT dep.default_relation_sql() = 'dep.items'::regclass,
          dep.default_relation_body() = 'dep.items'::regclass`).Scan(&sql, &body); err != nil || !sql || !body {
			t.Fatalf("default relation results %t, %t, error %v", sql, body, err)
		}
		for _, caller := range []string{"default_relation_sql", "default_relation_body"} {
			has(t, got, edge{"dep." + caller + "(v regclass)", "depends-on", "dep.items", "catalog"}, true)
		}
	})
	t.Run("index_handles", func(t *testing.T) {
		has(t, got, edge{"dep.index_handle", "selects", "dep.items.partial_key", "catalog"}, true)
		has(t, got, edge{"dep.index_handle", "selects", "dep.items.id", "catalog"}, true)
		has(t, got, edge{"dep.index_handle_defaults.target", "default", "dep.items.partial_key", "catalog"}, true)
		has(t, got, edge{"dep.index_handle_default(target regclass)", "depends-on", "dep.items.partial_key", "catalog"}, true)
		for e := range got {
			if e.source == "dep.backing_index_handle" && e.origin == "catalog" {
				t.Errorf("unexpected edge for excluded backing index: %+v", e)
			}
		}
	})
	t.Run("predicate_calls", func(t *testing.T) {
		for _, rel := range []string{"part", "part1"} {
			owner := "dep." + rel + ".check_call"
			has(t, got, edge{owner, "calls", "shadow.active(i integer)", "catalog"}, true)
			has(t, got, edge{owner, "executes", "dep.run()", "catalog"}, true)
			has(t, got, edge{owner, "calls", "dep.run()", "catalog"}, false)
		}
		for _, o := range excluded.Objects {
			if o.Schema == "shadow" {
				t.Errorf("excluded routine present: %s", o.Name)
			}
		}
	})
	t.Run("predicate_whole_row", func(t *testing.T) {
		for _, col := range []string{"id", "payload"} {
			has(t, got, edge{"dep.items.check_row", "reads", "dep.items." + col, "parsed"}, true)
			has(t, got, edge{"dep.items.check_const", "reads", "dep.items." + col, "parsed"}, false)
		}
		has(t, got, edge{"dep.items.check_field", "reads", "dep.items.id", "catalog"}, true)
		has(t, got, edge{"dep.items.check_field", "reads", "dep.items.payload", "parsed"}, false)
	})
	t.Run("included_columns", func(t *testing.T) {
		for name, key := range map[string]string{"pk": "id", "uq": "code"} {
			has(t, got, edge{"dep.covered." + name, "depends-on", "dep.covered.payload", "catalog"}, true)
			has(t, got, edge{"dep.covered." + name, "constrains", "dep.covered.payload", "catalog"}, false)
			has(t, got, edge{"dep.covered." + name, "constrains", "dep.covered." + key, "catalog"}, true)
		}
		for e := range got {
			if e.source == "dep.ref.fk" && e.kind == "depends-on" {
				t.Errorf("unexpected FK dependency: %+v", e)
			}
		}
	})
	t.Run("system_columns", func(t *testing.T) {
		has(t, got, edge{"dep.system_id", "selects", "dep.items", "catalog"}, true)
		has(t, got, edge{"dep.items.sys_policy", "reads", "dep.items", "catalog"}, true)
		has(t, got, edge{"dep.sys_fn()", "reads", "dep.items", "catalog"}, true)
		has(t, got, edge{"dep.mixed_id", "selects", "dep.items.id", "catalog"}, true)
		has(t, got, edge{"dep.mixed_id", "selects", "dep.items", "catalog"}, false)
		has(t, got, edge{"dep.update_sys()", "reads", "dep.items.id", "parsed"}, true)
		has(t, got, edge{"dep.update_sys()", "reads", "dep.items", "parsed"}, true)
		has(t, got, edge{"dep.delete_sys(t tid)", "reads", "dep.items", "parsed"}, true)
	})
}
