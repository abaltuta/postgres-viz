package integration

import (
	"slices"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exercisePLRowtypes(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	_, err := db.Exec(t.Context(), `
CREATE SCHEMA rt7;
CREATE SCHEMA rt7_omitted;
CREATE TABLE rt7.t(x int);
CREATE TYPE rt7_omitted.t AS (x int);
CREATE FUNCTION rt7.labeled() RETURNS int LANGUAGE plpgsql AS $$
<<"outer.scope">> DECLARE "r.dot" rt7.t%ROWTYPE;
BEGIN "outer.scope"."r.dot".x := 6; RETURN "outer.scope"."r.dot".x + 0; END "outer.scope";
$$;
CREATE FUNCTION rt7.named() RETURNS int LANGUAGE plpgsql AS $$
DECLARE r rt7.t; BEGIN r.x := 7; RETURN r.x + 0; END;
$$;
CREATE FUNCTION rt7.known_path() RETURNS int LANGUAGE plpgsql SET search_path = rt7,rt7_omitted AS $$
DECLARE r t; BEGIN r.x := 8; RETURN r.x + 0; END;
$$;
CREATE FUNCTION rt7.omitted_type() RETURNS int LANGUAGE plpgsql SET search_path = rt7_omitted,rt7 AS $$
DECLARE r t; BEGIN r.x := 9; RETURN r.x + 0; END;
$$;
SET search_path = rt7_omitted, public;
CREATE FUNCTION rt7.inherited_path() RETURNS int LANGUAGE plpgsql AS $$
DECLARE r t; BEGIN r.x := 10; RETURN r.x + 0; END;
$$;
`)
	if err != nil {
		t.Fatal(err)
	}
	defer func() {
		if _, err := db.Exec(t.Context(), "RESET search_path"); err != nil {
			t.Error(err)
		}
	}()
	s := read(scan("--schema", "rt7"))
	ids := map[string]string{}
	for _, o := range s.Objects {
		ids[o.Name] = o.ID
	}
	var col string
	for _, c := range s.Columns {
		if c.ObjectID == ids["t"] && c.Name == "x" {
			col = c.ID
		}
	}
	if col == "" {
		t.Fatal("snapshot missing rt7.t.x")
	}
	for _, tc := range []struct {
		call  string
		value int
		read  bool
	}{
		{"labeled()", 6, true},
		{"named()", 7, true},
		{"known_path()", 8, true},
		{"omitted_type()", 9, false},
		{"inherited_path()", 10, false},
	} {
		id := ids[tc.call]
		if id == "" {
			t.Fatalf("snapshot missing %s", tc.call)
		}
		var got int
		if err := db.QueryRow(t.Context(), "SELECT rt7."+tc.call).Scan(&got); err != nil || got != tc.value {
			t.Errorf("%s returned %d, want %d, error %v", tc.call, got, tc.value, err)
		}
		var reads, want []string
		for _, e := range s.Relationships {
			if e.Source == id && e.Kind == "reads" {
				reads = append(reads, e.Provenance+" "+e.Target)
			}
		}
		if tc.read {
			want = []string{"parsed " + col}
		}
		if !slices.Equal(reads, want) {
			t.Errorf("%s reads = %v, want %v", tc.call, reads, want)
		}
	}
	if !slices.Contains(s.Diagnostics.Warnings, "2 routines required fallback analysis") || len(s.Diagnostics.Unresolved) > 0 {
		t.Errorf("diagnostics: %+v", s.Diagnostics)
	}
}
