package integration

import (
	"strconv"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseNativeCatalogResolution(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	ctx := t.Context()
	if _, err := db.Exec(ctx, "CREATE SCHEMA native_catalog"); err != nil {
		t.Fatal(err)
	}
	t.Run("raw_search_path", func(t *testing.T) {
		var version int
		if err := db.QueryRow(ctx, "SELECT current_setting('server_version_num')::int").Scan(&version); err != nil {
			t.Fatal(err)
		}
		space := "\t"
		if version >= 170000 {
			space += "\v"
		}
		want := map[string]string{}
		for i, entry := range []struct{ schema, setting string }{
			{"Äpp", "ÄPP"},
			{"äpp", `"äpp"`},
			{"sales team", "sales team"},
			{strings.Repeat("x", 63), strings.Repeat("X", 70)},
			{strings.Repeat("é", 31), strings.Repeat("é", 32)},
			{`Comma, "quotes"`, `"Comma, ""quotes"""`},
			{`embedded"quote`, `embedded"quote`},
		} {
			qualified := pgx.Identifier{entry.schema, "source"}.Sanitize()
			_, err := db.Exec(ctx, "CREATE SCHEMA "+pgx.Identifier{entry.schema}.Sanitize()+
				"; CREATE TABLE "+qualified+" (value int)")
			if err != nil {
				t.Fatal(err)
			}
			if _, err := db.Exec(ctx, "INSERT INTO "+qualified+" VALUES ($1)", i+1); err != nil {
				t.Fatal(err)
			}
			if _, err := db.Exec(ctx, "SELECT set_config('search_path', $1, false)", space+entry.setting+"\f, native_catalog"); err != nil {
				t.Fatal(err)
			}
			fn := "native_catalog.read_source_" + strconv.Itoa(i)
			if _, err := db.Exec(ctx, "CREATE FUNCTION "+fn+"() RETURNS int LANGUAGE sql SET search_path FROM CURRENT AS 'SELECT value FROM source'"); err != nil {
				t.Fatal(err)
			}
			var got int
			if err := db.QueryRow(ctx, "SELECT "+fn+"()").Scan(&got); err != nil || got != i+1 {
				t.Fatalf("PostgreSQL search path %q: got %d, want %d (%v)", entry.setting, got, i+1, err)
			}
			want[qualified+".value"] = fn + "()"
		}
		if _, err := db.Exec(ctx, "RESET search_path"); err != nil {
			t.Fatal(err)
		}
		s := read(scan())
		for column, caller := range want {
			refs, err := s.References(column, 1)
			if err != nil {
				t.Fatal(err)
			}
			if len(refs.Paths) != 1 || refs.Paths[0][0].SourceName != caller {
				t.Errorf("%s: got references %v, want %s", column, refs.Paths, caller)
			}
		}
	})
	t.Run("function_style_cast", func(t *testing.T) {
		_, err := db.Exec(ctx, `
CREATE DOMAIN native_catalog.item_value AS text;
CREATE FUNCTION native_catalog.item_value(integer) RETURNS text LANGUAGE sql RETURN 'routine'::text;
CREATE FUNCTION native_catalog.mixed() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT item_value('sample') || item_value(17)$$;
CREATE FUNCTION native_catalog.qualified() RETURNS text LANGUAGE sql AS
  $$SELECT native_catalog.item_value('sample'::varchar)$$;
CREATE FUNCTION native_catalog.bound() RETURNS text LANGUAGE sql RETURN
  native_catalog.item_value('sample') || native_catalog.item_value(17);
CREATE DOMAIN native_catalog.qty AS bigint;
CREATE FUNCTION native_catalog.qty(bigint) RETURNS text LANGUAGE sql RETURN 'qty routine'::text;
CREATE FUNCTION native_catalog.typed_call() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT qty(17)$$;
CREATE FUNCTION native_catalog.typed_cast() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT qty('17'::varchar)::text$$;
CREATE DOMAIN native_catalog.with_default AS text;
CREATE FUNCTION native_catalog.with_default(integer, integer DEFAULT 1) RETURNS text LANGUAGE sql RETURN 'default routine'::text;
CREATE FUNCTION native_catalog.default_call() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT with_default(17)$$;
CREATE DOMAIN native_catalog.selected AS bigint;
CREATE FUNCTION native_catalog.selected(varchar) RETURNS text LANGUAGE sql RETURN 'varchar routine'::text;
CREATE FUNCTION native_catalog.selected(boolean) RETURNS text LANGUAGE sql RETURN 'boolean routine'::text;
CREATE TABLE native_catalog.inputs(value varchar);
INSERT INTO native_catalog.inputs VALUES ('17');
CREATE FUNCTION native_catalog.column_call() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT selected(value) FROM inputs$$;
CREATE TYPE native_catalog.pair AS (value int);
CREATE DOMAIN native_catalog.pair_domain AS native_catalog.pair;
CREATE TABLE native_catalog.row_inputs(value native_catalog.pair_domain);
INSERT INTO native_catalog.row_inputs VALUES (ROW(17)::native_catalog.pair_domain);
CREATE FUNCTION native_catalog.item_value(anyelement) RETURNS text LANGUAGE sql AS
  $$SELECT 'polymorphic routine'$$;
CREATE FUNCTION native_catalog.composite_call() RETURNS text LANGUAGE sql SET search_path=native_catalog AS
  $$SELECT item_value(value) FROM row_inputs$$;`)
		if err != nil {
			t.Fatal(err)
		}
		s := read(scan("--schema", "native_catalog"))
		for _, test := range []struct{ name, result, call string }{
			{"mixed", "sampleroutine", "item_value(17)"},
			{"qualified", "sample", ""},
			{"bound", "sampleroutine", "native_catalog.item_value(17)"},
			{"typed_call", "qty routine", "qty(17)"},
			{"typed_cast", "17", ""},
			{"default_call", "default routine", "with_default(17)"},
			{"column_call", "varchar routine", "selected(value)"},
			{"composite_call", "polymorphic routine", "item_value(value)"},
		} {
			var result string
			if err := db.QueryRow(ctx, "SELECT native_catalog."+test.name+"()").Scan(&result); err != nil || result != test.result {
				t.Fatalf("PostgreSQL %s: got %q, want %q (%v)", test.name, result, test.result, err)
			}
			var owner, sql string
			for _, obj := range s.Objects {
				if obj.Schema == "native_catalog" && obj.Name == test.name+"()" {
					owner = obj.ID
					break
				}
			}
			for _, definition := range s.Definitions {
				if definition.OwnerID == owner {
					sql = definition.SQL
					break
				}
			}
			if sql == "" {
				t.Fatalf("missing definition for %s", test.name)
			}
			calls, locations := 0, 0
			for _, edge := range s.Relationships {
				if edge.Kind != "calls" || edge.Source != owner {
					continue
				}
				calls++
				for _, evidence := range s.Evidence {
					if evidence.RelationshipID == edge.ID && evidence.Start != nil {
						locations++
						want := strings.Index(sql, test.call)
						if test.call == "" || *evidence.Start != want {
							t.Errorf("%s: got call location %d, want %d for %q in %s", test.name, *evidence.Start, want, test.call, sql)
						}
					}
				}
			}
			want := 0
			if test.call != "" {
				want = 1
			}
			if calls != want || locations != want {
				t.Errorf("%s: got %d call edges and %d locations, want %d each", test.name, calls, locations, want)
			}
		}
	})
}
