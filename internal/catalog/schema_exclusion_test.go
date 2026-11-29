package catalog

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func TestCaptureExcludedRoutineDependencies(t *testing.T) {
	url := os.Getenv("PGVIZ_TEST_DATABASE_URL")
	if url == "" {
		t.Skip("set PGVIZ_TEST_DATABASE_URL to run with PostgreSQL")
	}
	ctx := t.Context()
	db, err := pgx.Connect(ctx, url)
	if err != nil {
		t.Fatal("fixture connection failed")
	}
	defer func() { _ = db.Close(ctx) }()
	app := fmt.Sprintf("pgviz_exclusion_%d", time.Now().UnixNano())
	private := app + "_private"
	defer func() {
		_, _ = db.Exec(ctx, "DROP SCHEMA IF EXISTS "+app+" CASCADE; DROP SCHEMA IF EXISTS "+private+" CASCADE")
	}()
	sql := `CREATE SCHEMA APP; CREATE SCHEMA PRIVATE;
CREATE FUNCTION PRIVATE.direct_secret() RETURNS text LANGUAGE sql AS $$ SELECT 'pgviz_exclusion_canary_direct' $$;
CREATE FUNCTION PRIVATE.transitive_secret() RETURNS text LANGUAGE sql AS $$ SELECT 'pgviz_exclusion_canary_transitive' $$;
CREATE FUNCTION APP.wrapper() RETURNS text LANGUAGE sql RETURN PRIVATE.transitive_secret();
CREATE VIEW APP.exposed AS SELECT PRIVATE.direct_secret() AS a, APP.wrapper() AS b;`
	if _, err := db.Exec(ctx, strings.NewReplacer("APP", app, "PRIVATE", private).Replace(sql)); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name             string
		include, exclude []string
		wantSecrets      bool
	}{
		{name: "explicit exclusion", exclude: []string{private}},
		{name: "inclusion with exclusion", include: []string{app}, exclude: []string{private}},
		{name: "inclusion only", include: []string{app}, wantSecrets: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s, _, err := Capture(ctx, url, tc.include, tc.exclude, true)
			if err != nil {
				t.Fatal(err)
			}
			s.CompleteEvidence()
			path := filepath.Join(t.TempDir(), "captured.pgviz.json")
			if err := snapshot.Write(ctx, path, s); err != nil {
				t.Fatal(err)
			}
			raw, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			for _, name := range []string{"direct", "transitive"} {
				if contains := strings.Contains(string(raw), "pgviz_exclusion_canary_"+name); contains != tc.wantSecrets {
					t.Errorf("snapshot includes %s routine body = %t, want %t", name, contains, tc.wantSecrets)
				}
			}
			if _, err := s.References(app+".exposed.a", 1); err != nil {
				t.Errorf("included view column is unavailable: %v", err)
			}
		})
	}
}
