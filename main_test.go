package main

import (
	"encoding/json"
	"errors"
	"io"
	"path/filepath"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestFindSelectorsWithTabsAndLineBreaks(t *testing.T) {
	s := snapshot.New("test", nil, nil)
	s.Objects = []snapshot.Object{
		{ID: "t", Kind: "table", Schema: "public", Name: "table\tname"},
		{ID: "f", Kind: "function", Schema: "public", Name: "routine(\"arg\r\nname\" integer)"},
	}
	s.Columns = []snapshot.Column{{ID: "c", ObjectID: "t", Name: "column\\\n\"name", Type: "text", Position: 1}}
	file := filepath.Join(t.TempDir(), "snapshot.json")
	if err := snapshot.Write(t.Context(), file, s); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		term, kind, flag, id, raw string
	}{
		{"table", "table", "--object", "t", "public.\"table\tname\""},
		{"column", "column", "--column", "c", "public.\"table\tname\".\"column\\\n\"\"name\""},
		{"routine", "function", "--object", "f", "public.routine(\"arg\r\nname\" integer)"},
	} {
		t.Run(tc.kind, func(t *testing.T) {
			var output strings.Builder
			if err := run(t.Context(), []string{"find", "--file", file, tc.term}, &output, io.Discard); err != nil {
				t.Fatal(err)
			}
			var selector string
			for row := range strings.SplitSeq(strings.TrimSuffix(output.String(), "\n"), "\n") {
				kind, field, ok := strings.Cut(row, "\t")
				if !ok || strings.ContainsAny(field, "\t\r") {
					t.Fatalf("malformed find row %q in %q", row, output.String())
				}
				if kind == tc.kind {
					selector = field
				}
			}
			if selector == "" {
				t.Fatalf("missing %s selector in %q", tc.kind, output.String())
			}
			for _, value := range []string{selector, tc.raw} {
				output.Reset()
				args := []string{"refs", "--file", file, tc.flag, value, "--json"}
				if err := run(t.Context(), args, &output, io.Discard); err != nil {
					t.Fatalf("selector %q: %v", value, err)
				}
				var refs snapshot.References
				if err := json.Unmarshal([]byte(output.String()), &refs); err != nil {
					t.Fatal(err)
				}
				if refs.Column.ID+refs.Object.ID != tc.id {
					t.Errorf("selector %q returned %s, want ID %q", value, output.String(), tc.id)
				}
			}
		})
	}
}

type failingOutput struct {
	writes int
	err    error
}

func (w *failingOutput) Write(p []byte) (int, error) {
	if w.writes == 0 {
		return 0, w.err
	}
	w.writes--
	return len(p), nil
}

func TestFindAndTextRefsReturnOutputErrors(t *testing.T) {
	const file = "examples/simple/simple.pgviz.json"
	writeErr := errors.New("stdout unavailable")
	for _, tc := range []struct {
		name   string
		args   []string
		writes int
	}{
		{"find matches", []string{"find", "--file", file, "invoice"}, 1},
		{"find no matches", []string{"find", "--file", file, "no-match"}, 0},
		{"refs paths", []string{"refs", "--file", file, "--column", "ledger.invoices.total"}, 1},
		{"refs no paths", []string{"refs", "--file", file, "--column", "ledger.invoices.total", "--direction", "outgoing"}, 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			out := &failingOutput{writes: tc.writes, err: writeErr}
			if err := run(t.Context(), tc.args, out, io.Discard); !errors.Is(err, writeErr) {
				t.Errorf("run returned %v, want %v", err, writeErr)
			}
		})
	}
}
