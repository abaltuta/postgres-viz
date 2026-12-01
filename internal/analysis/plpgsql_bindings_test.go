package analysis

import (
	"fmt"
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPLQualifiedDeclarationAlias(t *testing.T) {
	for _, tc := range []struct{ name, label, variable, target, args string }{
		{"qualified", "source", "row_value", "source.row_value", ""},
		{"quoted", `"Source Label"`, `"Row Value"`, `"Source Label"."Row Value"`, ""},
		{"unqualified", "source", "row_value", "row_value", ""},
		{"positional", "source", "row_value", "$1", "p public.orders"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			shadow := ""
			if tc.name == "qualified" || tc.name == "quoted" {
				shadow = tc.variable + " public.customers;"
			}
			body := fmt.Sprintf(`
<<%s>>
DECLARE %s public.orders;
BEGIN
  DECLARE %s chosen ALIAS FOR %s;
  BEGIN
    RETURN chosen.total;
  END;
END`, tc.label, tc.variable, shadow, tc.target)
			s := scopeCatalog()
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: body, Args: tc.args,
				Definition: "CREATE FUNCTION f(" + tc.args + ") RETURNS numeric LANGUAGE plpgsql AS $$" + body + "$$"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == r.ID && e.Kind == "reads" {
					got = append(got, e.Target)
				}
			}
			if !slices.Equal(got, []string{"orders.total"}) {
				t.Errorf("reads = %v, want orders.total", got)
			}
		})
	}
}

func TestPLDeclarationIdentifierScope(t *testing.T) {
	for _, tc := range []struct{ name, declaration, spelling, canonical string }{
		{"combining", "AM\u0301ount", "am\u0301ount", "am\u0301ount"},
		{"quoted", `"aḿount"`, `"aḿount"`, "am\u0301ount"},
		{"ascii limit", strings.Repeat("A", 65), strings.Repeat("a", 65), strings.Repeat("a", 63)},
		{"UTF-8 fits", strings.Repeat("a", 61) + "éz", strings.Repeat("a", 61) + "éz", strings.Repeat("a", 61) + "é"},
		{"UTF-8 split", strings.Repeat("a", 62) + "éz", strings.Repeat("a", 62) + "éz", strings.Repeat("a", 62)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			body := fmt.Sprintf(`#variable_conflict use_variable
BEGIN
  DECLARE %s integer := 41;
  BEGIN
    PERFORM %s FROM orders AS inside_block;
  END;
  PERFORM %s FROM orders AS outside_block;
END`, tc.declaration, tc.spelling, tc.spelling)
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Body: body,
				Definition: "CREATE FUNCTION f() RETURNS void LANGUAGE plpgsql AS $$" + body + "$$"}
			s := scopeCatalog()
			s.Columns = append(s.Columns, snapshot.Column{ID: "orders.masked", ObjectID: "orders", Name: tc.canonical, Position: 5})
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
			var got []snapshot.Evidence
			for _, e := range s.Evidence {
				if e.RelationshipID == "reads|f|orders.masked" {
					got = append(got, e)
				}
			}
			start := units(r.Definition[:strings.LastIndex(r.Definition, tc.spelling)])
			end := start + units(tc.spelling)
			if len(got) != 1 || got[0].Start == nil || got[0].End == nil || *got[0].Start != start || *got[0].End != end {
				t.Errorf("expected one read at the outer identifier (%d-%d), got %+v", start, end, got)
			}
		})
	}
}

func TestPLQualifiedParenthesizedField(t *testing.T) {
	for _, tc := range []struct {
		name, body, span, want, args string
	}{
		{"qualified", "BEGIN RETURN (f.p).total; END", "(f.p).total", "orders.total", "p public.orders"},
		{"dotted", "BEGIN RETURN f.p.total; END", "f.p.total", "orders.total", "p public.orders"},
		{"bare", "BEGIN RETURN (p).total; END", "(p).total", "orders.total", "p public.orders"},
		{"quoted", `BEGIN RETURN (("f"."Row Value"))."Display Name"; END`, `(("f"."Row Value"))."Display Name"`, "orders.Display Name", `"Row Value" public.orders`},
		{"shadowed", "BEGIN DECLARE p public.customers; BEGIN RETURN (f.p).total; END; END", "(f.p).total", "orders.total", "p public.orders"},
		{"SQL precedence", "#variable_conflict use_column\nBEGIN RETURN (SELECT (f.p).total FROM composite_rows f); END", "f.p", "composite_rows.p", "p public.orders"},
		{"PL precedence", "#variable_conflict use_variable\nBEGIN RETURN (SELECT (f.p).total FROM composite_rows f); END", "(f.p).total", "orders.total", "p public.orders"},
		{"ambiguous", "#variable_conflict error\nBEGIN RETURN (SELECT (f.p).total FROM composite_rows f); END", "", "", "p public.orders"},
		{"range without matching field", "#variable_conflict use_column\nBEGIN RETURN (SELECT (f.p).total FROM customers f); END", "(f.p).total", "orders.total", "p public.orders"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			s.Objects = append(s.Objects, snapshot.Object{ID: "composite_rows", Name: "composite_rows", Schema: "public", Kind: "table"})
			s.Columns = append(s.Columns, snapshot.Column{ID: "composite_rows.p", ObjectID: "composite_rows", Name: "p", Position: 1})
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Args: tc.args, Body: tc.body,
				Definition: "CREATE FUNCTION f(" + tc.args + ") RETURNS numeric LANGUAGE plpgsql AS $$" + tc.body + "$$"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == r.ID && e.Kind == "reads" && strings.Contains(e.Target, ".") {
					got = append(got, e.Target)
				}
			}
			if tc.want == "" {
				issues := s.Diagnostics.Unresolved
				if len(issues) != 1 || issues[0].Reason != "ambiguous" || issues[0].Identifier != "f.p" || len(got) != 0 {
					t.Errorf("expected f.p ambiguity without column reads, got %+v and %v", s.Diagnostics, got)
				}
				return
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
			if !slices.Equal(got, []string{tc.want}) {
				t.Errorf("reads = %v, want %s", got, tc.want)
			}
			start := units(r.Definition[:strings.Index(r.Definition, tc.span)])
			end := start + units(tc.span)
			for _, e := range s.Evidence {
				if e.RelationshipID == "reads|f|"+tc.want && e.Start != nil && e.End != nil && *e.Start == start && *e.End == end {
					return
				}
			}
			t.Errorf("missing evidence span for %q", tc.span)
		})
	}
}
