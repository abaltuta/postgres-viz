package analysis

import (
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLScopeAcrossCommentEndingsAndDollarTags(t *testing.T) {
	const source = `#variable_conflict use_variable
BEGIN
  -- The nested variable is visible only in its block.
  PERFORM $tag$; BEGIN END;$tag$; DECLARE total numeric := 41; BEGIN
    PERFORM total FROM orders AS inside_block;
  END;
  PERFORM total FROM orders AS outside_block;
END;`
	for _, line := range []struct{ name, ending string }{{"LF", "\n"}, {"CRLF", "\r\n"}, {"CR", "\r"}} {
		for _, tag := range []string{"tag", "δ", "💡"} {
			t.Run(line.name+"/"+tag, func(t *testing.T) {
				body := strings.ReplaceAll(strings.ReplaceAll(source, "\n", line.ending), "$tag$", "$"+tag+"$")
				r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: body,
					Definition: "CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$" + body + "$$"}
				s := scopeCatalog()
				if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
					t.Fatal(err)
				}
				if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
					t.Errorf("diagnostics: %+v", s.Diagnostics)
				}
				const edge = "reads|f|orders.total"
				at := strings.Index(r.Definition, "total FROM orders AS outside_block")
				start := units(r.Definition[:at])
				end := start + len("total")
				var matches []snapshot.Evidence
				for _, e := range s.Evidence {
					if e.RelationshipID == edge {
						matches = append(matches, e)
					}
				}
				if len(matches) != 1 || matches[0].Start == nil || matches[0].End == nil || *matches[0].Start != start || *matches[0].End != end {
					t.Errorf("expected one read at the outer total (%d–%d), got %+v", start, end, matches)
				}
			})
		}
	}
}
