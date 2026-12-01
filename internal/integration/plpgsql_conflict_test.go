package integration

import (
	"context"
	"slices"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exercisePLVariableConflict(t *testing.T, conn string, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	// A fresh backend can preserve the quoted spelling in proconfig before
	// PL/pgSQL loads and registers the canonical option name.
	db, err := pgx.Connect(t.Context(), conn)
	if err != nil {
		t.Fatal("cannot connect to conflict-policy fixture database")
	}
	defer func() { _ = db.Close(context.Background()) }()
	_, err = db.Exec(t.Context(), `CREATE SCHEMA pl_conflict;
CREATE TABLE pl_conflict.inputs(value integer);
INSERT INTO pl_conflict.inputs VALUES (19);
CREATE FUNCTION pl_conflict.config_column() RETURNS int LANGUAGE plpgsql
SET "PLPGSQL.Variable_Conflict" TO 'USE_COLUMN' AS $$
DECLARE value integer := 41;
BEGIN RETURN (SELECT value FROM pl_conflict.inputs); END;
$$;
CREATE FUNCTION pl_conflict.config_variable() RETURNS int LANGUAGE plpgsql
SET plpgsql.variable_conflict TO use_variable AS $$
DECLARE value integer := 41;
BEGIN RETURN (SELECT value FROM pl_conflict.inputs); END;
$$;
CREATE FUNCTION pl_conflict.inline_column() RETURNS int LANGUAGE plpgsql
SET plpgsql.variable_conflict TO use_variable AS $$
#variable_conflict use_column
DECLARE value integer := 41;
BEGIN RETURN (SELECT value FROM pl_conflict.inputs); END;
$$;`)
	if err != nil {
		t.Fatal(err)
	}
	s := read(scan("--schema", "pl_conflict"))
	ids := map[string]string{}
	for _, o := range s.Objects {
		ids[o.Name] = o.ID
	}
	relation := ids["inputs"]
	var column string
	for _, c := range s.Columns {
		if c.ObjectID == relation && c.Name == "value" {
			column = c.ID
		}
	}
	if relation == "" || column == "" {
		t.Fatal("snapshot missing inputs.value")
	}
	for _, tc := range []struct {
		call, target string
		want         int
	}{
		{"config_column()", column, 19},
		{"config_variable()", relation, 41},
		{"inline_column()", column, 19},
	} {
		id := ids[tc.call]
		if id == "" {
			t.Fatalf("snapshot missing %s", tc.call)
		}
		var got int
		if err := db.QueryRow(t.Context(), "SELECT pl_conflict."+tc.call).Scan(&got); err != nil || got != tc.want {
			t.Errorf("%s returned %d, want %d, error %v", tc.call, got, tc.want, err)
		}
		var reads []string
		for _, e := range s.Relationships {
			if e.Source == id && e.Kind == "reads" {
				reads = append(reads, e.Target+" "+e.Provenance)
			}
		}
		if want := []string{tc.target + " parsed"}; !slices.Equal(reads, want) {
			t.Errorf("%s reads = %v, want %v", tc.call, reads, want)
		}
	}
	if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
		t.Errorf("diagnostics: %+v", s.Diagnostics)
	}
}
