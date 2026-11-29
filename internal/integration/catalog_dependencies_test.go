package integration

import (
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseCatalogDependencies(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	_, err := db.Exec(t.Context(), `CREATE SCHEMA dep;
CREATE SCHEMA shadow;
CREATE TABLE public.shared (id int);
CREATE TABLE shadow.shared (id int);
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
CREATE FUNCTION dep.sys_fn() RETURNS tid LANGUAGE SQL RETURN (SELECT ctid FROM dep.items LIMIT 1);`)
	if err != nil {
		t.Fatal(err)
	}
	database := pgx.Identifier{db.Config().Database}.Sanitize()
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
	got := edges(scoped)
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
		has(t, got, edge{"dep.sys_fn()", "depends-on", "dep.items", "catalog"}, true)
		has(t, got, edge{"dep.mixed_id", "selects", "dep.items.id", "catalog"}, true)
		has(t, got, edge{"dep.mixed_id", "selects", "dep.items", "catalog"}, false)
	})
}
