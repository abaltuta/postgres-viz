package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestPerformLocationsWithTrailingComments(t *testing.T) {
	for _, tc := range []struct {
		name, inert, executable string
	}{
		{"block comment", "-- SELECT public.f()\n", "PERFORM public.f() /* outer /* nested */ end */;"},
		{"line comment", "PERFORM '🍒 SELECT public.f()';\n", "PERFORM public.f() -- trailing\n;"},
		{"same line", "PERFORM 'PERFORM public.f()'; ", "PERFORM public.f() /* first */; PERFORM public.f() /* second */;"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			body := "BEGIN\n" + tc.inert + tc.executable + "\nEND"
			prefix := "CREATE FUNCTION public.caller() RETURNS void LANGUAGE plpgsql AS $$BEGIN\n" + tc.inert
			def := prefix + tc.executable + "\nEND$$"
			s := snapshot.Snapshot{Objects: []snapshot.Object{{ID: "f", Kind: "function", Schema: "public"}}}
			routines := []snapshot.Routine{{ID: "caller", Language: "plpgsql", Schema: "public", Body: body, Definition: def},
				{ID: "f", Name: "f", Schema: "public"}}
			if err := Analyze(t.Context(), &s, routines); err != nil {
				t.Fatal(err)
			}
			var got, want [][2]int
			for _, e := range s.Evidence {
				if e.RelationshipID == "calls|caller|f" && e.Start != nil && e.End != nil {
					got = append(got, [2]int{*e.Start, *e.End})
				}
			}
			const name = "public.f"
			for offset := 0; ; {
				at := strings.Index(tc.executable[offset:], name)
				if at < 0 {
					break
				}
				start := units(prefix + tc.executable[:offset+at])
				want = append(want, [2]int{start, start + len(name)})
				offset += at + len(name)
			}
			if !slices.Equal(got, want) {
				t.Errorf("call spans = %v, want %v", got, want)
			}
		})
	}
}

func TestUnverifiedPerformKeepsSnippet(t *testing.T) {
	const body = "BEGIN\n-- SELECT public.f()\nPERFORM public.f();\nEND"
	def := "/* " + body + " */ CREATE FUNCTION public.caller() RETURNS void LANGUAGE plpgsql AS $$" + body + "$$"
	s := snapshot.Snapshot{Objects: []snapshot.Object{{ID: "f", Kind: "function", Schema: "public"}}}
	routines := []snapshot.Routine{{ID: "caller", Language: "plpgsql", Schema: "public", Body: body, Definition: def},
		{ID: "f", Name: "f", Schema: "public"}}
	if err := Analyze(t.Context(), &s, routines); err != nil {
		t.Fatal(err)
	}
	if len(s.Evidence) != 1 {
		t.Fatalf("got %d call occurrences, want 1", len(s.Evidence))
	}
	e := s.Evidence[0]
	if e.RelationshipID != "calls|caller|f" || e.Start != nil || e.End != nil || !strings.Contains(e.Snippet, "public.f") {
		t.Errorf("call evidence = %+v, want the snippet without an exact span", e)
	}
}
