package catalog

import (
	"fmt"
	"os"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/jackc/pgx/v5"
)

func TestCaptureTriggerWhenColumns(t *testing.T) {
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
	schema := fmt.Sprintf("pgviz_trigger_%d", time.Now().UnixNano())
	defer func() { _, _ = db.Exec(ctx, "DROP SCHEMA IF EXISTS "+schema+" CASCADE") }()
	sql := `CREATE SCHEMA APP;
CREATE TABLE APP.items (watched int, changed int, audited int, unused int);
CREATE TABLE APP.partitioned (watched int, changed int, audited int, unused int) PARTITION BY RANGE (watched);
CREATE TABLE APP.child (audited int, unused int, watched int, changed int);
ALTER TABLE APP.partitioned ATTACH PARTITION APP.child FOR VALUES FROM (0) TO (100);
CREATE FUNCTION APP.before_write() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RETURN NEW; END $$;
CREATE TRIGGER conditional BEFORE UPDATE OF watched, changed ON APP.items FOR EACH ROW
  WHEN (NEW.audited <> OLD.audited AND NEW.changed > 0) EXECUTE FUNCTION APP.before_write();
CREATE TRIGGER conditional BEFORE UPDATE OF watched, changed ON APP.partitioned FOR EACH ROW
  WHEN (NEW.audited <> OLD.audited AND NEW.changed > 0) EXECUTE FUNCTION APP.before_write();`
	if _, err := db.Exec(ctx, strings.ReplaceAll(sql, "APP", schema)); err != nil {
		t.Fatal(err)
	}
	s, _, err := Capture(ctx, url, []string{schema}, nil, true)
	if err != nil {
		t.Fatal(err)
	}
	s.CompleteEvidence()
	for _, table := range []string{"items", "partitioned", "child"} {
		for column, want := range map[string][]string{
			"watched": {"update-of"}, "changed": {"reads", "update-of"}, "audited": {"reads"}, "unused": {},
		} {
			target := schema + "." + table + "." + column
			refs, err := s.References(target, 1)
			if err != nil {
				t.Fatal(err)
			}
			var kinds []string
			for _, path := range refs.Paths {
				hop := path[0]
				if hop.SourceName != schema+"."+table+".conditional" {
					continue
				}
				kinds = append(kinds, hop.Kind)
				if hop.Provenance != "catalog" || len(hop.Evidence) != 1 || !strings.Contains(hop.Evidence[0].Definition, "WHEN (") {
					t.Errorf("%s %s is missing trigger definition evidence: %+v", target, hop.Kind, hop.Evidence)
				}
			}
			slices.Sort(kinds)
			if !slices.Equal(kinds, want) {
				t.Errorf("%s trigger edge kinds = %v, want %v", target, kinds, want)
			}
		}
	}
}
