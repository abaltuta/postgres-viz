package integration

import (
	"encoding/json"
	"os/exec"
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exerciseViewLineage(t *testing.T, db *pgx.Conn, scan func(...string) string, binary string) {
	t.Helper()
	if _, err := db.Exec(t.Context(), `CREATE SCHEMA view_lineage;
CREATE TABLE view_lineage.items (id int, amount int, tax int, active boolean);
CREATE VIEW view_lineage.middle (gross, sibling) AS
 SELECT amount + tax, id FROM view_lineage.items WHERE active;
CREATE MATERIALIZED VIEW view_lineage.outer_report AS
 SELECT gross AS total, sibling FROM view_lineage.middle;
CREATE VIEW view_lineage.sibling_report AS
 SELECT sibling AS item_id FROM view_lineage.middle;`); err != nil {
		t.Fatal(err)
	}
	path := scan("--schema", "view_lineage")
	for _, tc := range []struct {
		column, direction string
		middle            string
		endpoints         []string
	}{
		{"view_lineage.items.amount", "incoming", "view_lineage.middle.gross", []string{"view_lineage.outer_report.total"}},
		{"view_lineage.outer_report.total", "outgoing", "view_lineage.middle.gross", []string{"view_lineage.items.amount", "view_lineage.items.tax"}},
	} {
		out, err := exec.CommandContext(t.Context(), binary, "refs", "--file", path, "--column", tc.column, "--direction", tc.direction, "--depth", "2", "--json").CombinedOutput()
		if err != nil {
			t.Fatalf("CLI refs failed: %v\n%s", err, out)
		}
		var refs snapshot.References
		if err := json.Unmarshal(out, &refs); err != nil {
			t.Fatal(err)
		}
		matched := map[string]bool{}
		retainedCatalog := false
		for _, path := range refs.Paths {
			var chain []string
			for _, hop := range path {
				name := hop.SourceName
				if tc.direction == "outgoing" {
					name = hop.TargetName
				}
				if strings.HasSuffix(name, ".sibling") || strings.HasPrefix(name, "view_lineage.sibling_report") || name == "view_lineage.items.id" || name == "view_lineage.items.active" {
					t.Errorf("unrelated column on %s %s: %s", tc.direction, tc.column, name)
				}
				chain = append(chain, name)
			}
			if len(chain) == 2 && chain[0] == tc.middle && slices.Contains(tc.endpoints, chain[1]) {
				matched[chain[1]] = true
				for _, hop := range path {
					if hop.Kind != "selects" || hop.Provenance != "parsed" {
						t.Errorf("expected parsed selects: %+v", hop)
					}
				}
			}
			if len(path) == 1 && path[0].SourceName == "view_lineage.middle" && path[0].Provenance == "catalog" && len(path[0].Evidence) > 0 {
				retainedCatalog = true
			}
		}
		if len(matched) != len(tc.endpoints) || (tc.direction == "incoming" && !retainedCatalog) {
			t.Errorf("missing lineage or original catalog evidence in %s %s: %s", tc.direction, tc.column, out)
		}
	}
}
