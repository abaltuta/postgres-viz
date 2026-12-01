package integration

import (
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseCatalogBindings(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	_, err := db.Exec(t.Context(), `
CREATE SCHEMA catalog_bindings;
CREATE SCHEMA binding_hidden;
CREATE TABLE public.path_items(payload int);
CREATE TABLE binding_hidden.path_items(payload int);
CREATE TABLE public.path_unique(payload int);
INSERT INTO public.path_items VALUES (101);
INSERT INTO binding_hidden.path_items VALUES (303);
INSERT INTO public.path_unique VALUES (202);
CREATE FUNCTION catalog_bindings.caller_sql() RETURNS int LANGUAGE sql
AS $$ SELECT payload FROM path_items $$;
CREATE FUNCTION catalog_bindings.caller_pl() RETURNS int LANGUAGE plpgsql
AS $$ BEGIN RETURN (SELECT payload FROM path_items); END $$;
CREATE FUNCTION catalog_bindings.caller_qualified() RETURNS int LANGUAGE sql
AS $$ SELECT payload FROM public.path_items $$;
CREATE FUNCTION catalog_bindings.caller_fixed() RETURNS int LANGUAGE sql
SET search_path = public, binding_hidden AS $$ SELECT payload FROM path_items $$;
CREATE FUNCTION catalog_bindings.caller_unique() RETURNS int LANGUAGE sql
AS $$ SELECT payload FROM path_unique $$;
CREATE FUNCTION catalog_bindings.caller_standard() RETURNS int LANGUAGE sql
RETURN (SELECT payload FROM path_items);
CREATE VIEW catalog_bindings.caller_view AS SELECT payload FROM path_items;
DO $$ BEGIN
  PERFORM set_config('search_path', 'binding_hidden,public', true);
  IF ROW(catalog_bindings.caller_sql(), catalog_bindings.caller_pl(), catalog_bindings.caller_qualified(),
         catalog_bindings.caller_fixed(), catalog_bindings.caller_unique(), catalog_bindings.caller_standard(),
         (SELECT payload FROM catalog_bindings.caller_view))
     IS DISTINCT FROM ROW(303, 303, 101, 101, 202, 101, 101)
  THEN RAISE EXCEPTION 'caller search path controls failed'; END IF;
END $$;
CREATE TABLE catalog_bindings.orders(id int, amount int);
CREATE TABLE catalog_bindings."Old Batch"(amount int);
CREATE TABLE catalog_bindings.new_batch(amount int);
CREATE TABLE catalog_bindings.transition_log(old_amount int, new_amount int, physical_amount int, cte_amount int);
INSERT INTO catalog_bindings.new_batch VALUES (800);
INSERT INTO catalog_bindings.orders VALUES (1, 21);
CREATE FUNCTION catalog_bindings.transition_read() RETURNS trigger LANGUAGE plpgsql
SET search_path = catalog_bindings AS $$
BEGIN
  INSERT INTO transition_log SELECT
    (SELECT sum(b.amount) FROM "Old Batch" b),
    (SELECT sum(new_batch.amount) FROM new_batch),
    (SELECT sum(new_batch.amount) FROM catalog_bindings.new_batch),
    (WITH new_batch(amount) AS (SELECT 700) SELECT sum(new_batch.amount) FROM new_batch);
  RETURN NULL;
END $$;
CREATE TRIGGER read_transition AFTER UPDATE ON catalog_bindings.orders
REFERENCING OLD TABLE AS "Old Batch" NEW TABLE AS new_batch FOR EACH STATEMENT
EXECUTE FUNCTION catalog_bindings.transition_read();
UPDATE catalog_bindings.orders SET amount = 32;
CREATE TRIGGER read_transition_again AFTER UPDATE ON catalog_bindings.orders
REFERENCING OLD TABLE AS "Old Batch" NEW TABLE AS new_batch FOR EACH STATEMENT
EXECUTE FUNCTION catalog_bindings.transition_read();

CREATE TABLE catalog_bindings.other_orders(amount int);
CREATE TABLE binding_hidden.third_orders(amount int);
CREATE FUNCTION catalog_bindings.shared_transition() RETURNS trigger LANGUAGE plpgsql
SET search_path = catalog_bindings AS $$
BEGIN PERFORM new_batch.amount FROM new_batch; RETURN NULL; END $$;
CREATE TRIGGER read_shared AFTER INSERT ON catalog_bindings.orders
REFERENCING NEW TABLE AS new_batch FOR EACH STATEMENT EXECUTE FUNCTION catalog_bindings.shared_transition();
CREATE TRIGGER read_shared AFTER INSERT ON catalog_bindings.other_orders
REFERENCING NEW TABLE AS new_batch FOR EACH STATEMENT EXECUTE FUNCTION catalog_bindings.shared_transition();
CREATE FUNCTION catalog_bindings.partial_transition() RETURNS trigger LANGUAGE plpgsql
SET search_path = catalog_bindings AS $$
BEGIN PERFORM new_batch.amount FROM new_batch; RETURN NULL; END $$;
CREATE TRIGGER read_partial AFTER DELETE ON catalog_bindings.orders
REFERENCING OLD TABLE AS new_batch FOR EACH STATEMENT EXECUTE FUNCTION catalog_bindings.partial_transition();
CREATE TRIGGER read_partial AFTER DELETE ON binding_hidden.third_orders
FOR EACH STATEMENT EXECUTE FUNCTION catalog_bindings.partial_transition();
CREATE FUNCTION catalog_bindings.hidden_transition() RETURNS trigger LANGUAGE plpgsql
SET search_path = catalog_bindings AS $$
BEGIN PERFORM new_batch.amount FROM new_batch; RETURN NULL; END $$;
CREATE TRIGGER read_hidden AFTER INSERT ON binding_hidden.third_orders
REFERENCING NEW TABLE AS new_batch FOR EACH STATEMENT EXECUTE FUNCTION catalog_bindings.hidden_transition();

CREATE TABLE public.arg_source(id int, amount int);
CREATE TABLE catalog_bindings.arg_source(id int, amount int, sibling int);
CREATE DOMAIN public.arg_scalar AS int;
CREATE TABLE catalog_bindings.arg_scalar(amount int);
CREATE FUNCTION catalog_bindings.argument_sql(p public.arg_source) RETURNS int LANGUAGE sql
SET search_path = catalog_bindings AS $$ SELECT (p).amount; $$;
CREATE FUNCTION catalog_bindings.argument_standard(p public.arg_source) RETURNS int LANGUAGE sql
SET search_path = catalog_bindings RETURN (p).amount;
CREATE FUNCTION catalog_bindings.argument_sql_modes(OUT result int, INOUT p public.arg_source) LANGUAGE sql
SET search_path = catalog_bindings AS $$ SELECT ($1).amount, $1; $$;
CREATE FUNCTION catalog_bindings.argument_pl_modes(OUT result int, INOUT p public.arg_source) LANGUAGE plpgsql
SET search_path = catalog_bindings AS $$ BEGIN result := $2.amount; RETURN; END $$;
CREATE FUNCTION catalog_bindings.argument_control(p catalog_bindings.arg_source) RETURNS int LANGUAGE sql
SET search_path = catalog_bindings AS $$ SELECT ($1).amount; $$;
CREATE FUNCTION catalog_bindings.argument_domain(p public.arg_scalar) RETURNS int LANGUAGE sql
SET search_path = catalog_bindings AS $$ SELECT p; $$;

CREATE TABLE catalog_bindings.writer(loopval int, dynamic_loop int, untouched int, copied int);
CREATE FUNCTION catalog_bindings.loop_write() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  local_value int;
  c CURSOR FOR SELECT 9 AS untouched;
BEGIN
  FOR NEW.loopval, local_value IN SELECT 44, 0 LOOP NULL; END LOOP;
  FOR NEW.dynamic_loop IN EXECUTE 'SELECT 55' LOOP NULL; END LOOP;
  DECLARE NEW record;
  BEGIN
    FOR NEW IN SELECT 1 AS untouched LOOP NULL; END LOOP;
    FOR NEW.untouched IN SELECT 2 LOOP NULL; END LOOP;
  END;
  DECLARE NEW integer;
  BEGIN
    FOR NEW IN SELECT 3 LOOP NULL; END LOOP;
  END;
  FOR NEW IN c LOOP NULL; END LOOP;
  RETURN NEW;
END $$;
CREATE TRIGGER write_with_loop BEFORE INSERT ON catalog_bindings.writer
FOR EACH ROW EXECUTE FUNCTION catalog_bindings.loop_write();
INSERT INTO catalog_bindings.writer VALUES (0, 0, 8, 0);
DO $$ BEGIN
  IF NOT (SELECT ROW(loopval, dynamic_loop, untouched, copied) = ROW(44, 55, 8, 0) FROM catalog_bindings.writer)
  THEN RAISE EXCEPTION 'query loop assignments did not persist'; END IF;
END $$;
CREATE FUNCTION catalog_bindings.loop_whole() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  FOR NEW IN SELECT 1 AS loopval, 2 AS dynamic_loop, 3 AS untouched, 4 AS copied LOOP NULL; END LOOP;
  RETURN NEW;
END $$;
CREATE TRIGGER write_whole_with_loop BEFORE UPDATE ON catalog_bindings.writer
FOR EACH ROW EXECUTE FUNCTION catalog_bindings.loop_whole();
UPDATE catalog_bindings.writer SET copied = 7;

CREATE TABLE catalog_bindings.exclusion_row(id int, payload text, included int);
ALTER TABLE catalog_bindings.exclusion_row ADD CONSTRAINT row_key
EXCLUDE USING btree ((hash_record(exclusion_row.*)) WITH =) INCLUDE (included);
ALTER TABLE catalog_bindings.exclusion_row ADD CONSTRAINT row_predicate
EXCLUDE USING btree (payload WITH =) WHERE (hash_record(exclusion_row.*) <> 0);
ALTER TABLE catalog_bindings.exclusion_row ADD CONSTRAINT scalar_key
EXCLUDE USING btree ((length(payload)) WITH =);
ALTER TABLE catalog_bindings.exclusion_row ADD CONSTRAINT plain_key
EXCLUDE USING btree (payload WITH =) INCLUDE (included);
`)
	if err != nil {
		t.Fatal(err)
	}
	var native bool
	err = db.QueryRow(t.Context(), `SELECT
  (SELECT ROW(old_amount, new_amount, physical_amount, cte_amount) = ROW(21, 32, 800, 700)
   FROM catalog_bindings.transition_log)
  AND (SELECT ROW(loopval, dynamic_loop, untouched, copied) = ROW(1, 2, 3, 4) FROM catalog_bindings.writer)
  AND catalog_bindings.argument_sql(ROW(1,21)::public.arg_source) = 21
  AND catalog_bindings.argument_standard(ROW(1,22)::public.arg_source) = 22
  AND (SELECT result = 23 FROM catalog_bindings.argument_sql_modes(ROW(1,23)::public.arg_source))
  AND (SELECT result = 24 FROM catalog_bindings.argument_pl_modes(ROW(1,24)::public.arg_source))
  AND catalog_bindings.argument_control(ROW(1,25,2)::catalog_bindings.arg_source) = 25
  AND catalog_bindings.argument_domain(26::public.arg_scalar) = 26`).Scan(&native)
	if err != nil || !native {
		t.Fatalf("native fixture controls = %v, error %v", native, err)
	}

	all := read(scan("--schema", "catalog_bindings", "--schema", "public"))
	assert := func(s *snapshot.Snapshot, owner, kind string, want ...string) {
		t.Helper()
		objects := map[string]string{}
		var id string
		for _, o := range s.Objects {
			objects[o.ID] = o.Schema + "." + o.Name
			if o.Schema == "catalog_bindings" && (o.Name == owner || strings.HasPrefix(o.Name, owner+"(")) {
				id = o.ID
			}
		}
		for _, c := range s.Columns {
			objects[c.ID] = objects[c.ObjectID] + "." + c.Name
		}
		if id == "" {
			t.Fatalf("missing fixture object %s", owner)
		}
		var got []string
		for _, e := range s.Relationships {
			if e.Source == id && e.Kind == kind {
				got = append(got, objects[e.Target])
			}
		}
		slices.Sort(got)
		if !slices.Equal(got, want) {
			t.Errorf("%s %s = %v, want %v", owner, kind, got, want)
		}
	}
	assert(all, "transition_read", "reads", "catalog_bindings.new_batch.amount", "catalog_bindings.orders.amount")
	assert(all, "shared_transition", "reads")
	assert(all, "partial_transition", "reads")
	assert(all, "hidden_transition", "reads")
	for _, owner := range []string{"argument_sql", "argument_standard", "argument_pl_modes"} {
		assert(all, owner, "reads", "public.arg_source.amount")
	}
	assert(all, "argument_sql_modes", "reads", "public.arg_source.amount", "public.arg_source.id")
	assert(all, "argument_control", "reads", "catalog_bindings.arg_source.amount")
	assert(all, "argument_domain", "reads")
	assert(all, "loop_write", "modifies", "catalog_bindings.writer.dynamic_loop", "catalog_bindings.writer.loopval")
	assert(all, "loop_whole", "modifies", "catalog_bindings.writer.copied", "catalog_bindings.writer.dynamic_loop",
		"catalog_bindings.writer.loopval", "catalog_bindings.writer.untouched")
	for _, owner := range []string{"row_key", "row_predicate"} {
		assert(all, owner, "reads", "catalog_bindings.exclusion_row.id", "catalog_bindings.exclusion_row.included",
			"catalog_bindings.exclusion_row.payload")
	}
	for _, o := range all.Objects {
		if o.Schema == "catalog_bindings" && o.Kind == "index" {
			t.Errorf("exported exclusion backing index %s", o.Name)
		}
	}
	assert(all, "scalar_key", "reads", "catalog_bindings.exclusion_row.payload")
	assert(all, "plain_key", "reads")
	assert(all, "plain_key", "constrains", "catalog_bindings.exclusion_row.payload")
	assert(all, "plain_key", "depends-on", "catalog_bindings.exclusion_row.included")

	for _, spec := range []struct {
		name string
		args []string
	}{
		{"include", nil},
		{"exclude", []string{"--exclude-schema", "binding_hidden"}},
		{"full", []string{}},
	} {
		t.Logf("checking caller search path with %s capture", spec.name)
		s := all
		if spec.args != nil {
			s = read(scan(spec.args...))
		}
		for _, owner := range []string{"caller_sql", "caller_pl"} {
			assert(s, owner, "reads")
		}
		for _, owner := range []string{"caller_qualified", "caller_fixed", "caller_standard"} {
			assert(s, owner, "reads", "public.path_items.payload")
		}
		assert(s, "caller_unique", "reads", "public.path_unique.payload")
		assert(s, "caller_view", "selects", "public.path_items.payload")
		for _, o := range s.Objects {
			if spec.name != "full" && o.Schema == "binding_hidden" && o.Name == "path_items" {
				t.Errorf("filtered scan exports omitted relation %s.%s", o.Schema, o.Name)
			}
		}
	}

	subset := read(scan("--schema", "catalog_bindings"))
	for _, owner := range []string{"argument_sql", "argument_standard", "argument_sql_modes", "argument_pl_modes", "argument_domain"} {
		assert(subset, owner, "reads")
	}
}
