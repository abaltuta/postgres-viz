package main

import (
	"bytes"
	"encoding/json"
	"errors"
	"io"
	"path/filepath"
	"strconv"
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

func TestFindSelectorsForCollidingObjectLabels(t *testing.T) {
	s := snapshot.New("test", nil, nil)
	s.Objects = []snapshot.Object{
		{ID: "parent", Kind: "table", Schema: "public", Name: "orders"},
		{ID: "public.invoice", Kind: "policy", Schema: "public", Name: "audit", ParentID: "parent"},
		{ID: "constraint\t\n\"", Kind: "constraint", Schema: "public", Name: "audit", ParentID: "parent"},
		{ID: "trigger", Kind: "trigger", Schema: "public", Name: "audit", ParentID: "parent"},
		{ID: "invoice", Kind: "view", Schema: "public", Name: "invoice"},
		{ID: "literal", Kind: "table", Schema: "@id:", Name: "trigger"},
	}
	file := filepath.Join(t.TempDir(), "snapshot.json")
	if err := snapshot.Write(t.Context(), file, s); err != nil {
		t.Fatal(err)
	}
	var output strings.Builder
	runCLI := func(args ...string) error {
		output.Reset()
		return run(t.Context(), args, &output, io.Discard)
	}
	readID := func(selector string) string {
		t.Helper()
		if err := runCLI("refs", "--file", file, "--object", selector, "--json"); err != nil {
			t.Fatalf("selector %q: %v", selector, err)
		}
		var refs snapshot.References
		if err := json.Unmarshal([]byte(output.String()), &refs); err != nil {
			t.Fatal(err)
		}
		return refs.Object.ID
	}
	if err := runCLI("find", "--file", file, "orders.audit"); err != nil {
		t.Fatal(err)
	}
	wantIDs := map[string]string{"policy": "public.invoice", "constraint": "constraint\t\n\"", "trigger": "trigger"}
	for _, row := range strings.Split(strings.TrimSuffix(output.String(), "\n"), "\n") {
		kind, selector, ok := strings.Cut(row, "\t")
		want, found := wantIDs[kind]
		if !ok || !found || strings.ContainsAny(selector, "\t\r") {
			t.Fatalf("unexpected result %q", row)
		}
		if got := readID(selector); got != want {
			t.Errorf("selector %q returned ID %q, want %q", selector, got, want)
		}
		delete(wantIDs, kind)
	}
	if len(wantIDs) != 0 {
		t.Errorf("missing results for %v", wantIDs)
	}
	if err := runCLI("refs", "--file", file, "--object", "public.orders.audit"); err == nil || !strings.Contains(err.Error(), "ambiguous") {
		t.Errorf("expected ambiguous object error, got %v", err)
	}
	for selector, want := range map[string]string{"public.invoice": "invoice", `"@id:".trigger`: "literal"} {
		if got := readID(selector); got != want {
			t.Errorf("selector %q returned ID %q, want %q", selector, got, want)
		}
	}
}

func TestJSONRefsOutput(t *testing.T) {
	s := snapshot.New("test <&>", nil, nil)
	for _, name := range []string{"leaf", "middle", "caller_z", "caller_a", "other", "isolated"} {
		s.Objects = append(s.Objects, snapshot.Object{ID: name, Kind: "function", Schema: "public", Name: name + "()"})
	}
	s.Relationships = []snapshot.Relationship{
		{ID: "middle-leaf", Source: "middle", Target: "leaf", Kind: "calls", Provenance: "catalog"},
		{ID: "caller-z-middle", Source: "caller_z", Target: "middle", Kind: "calls", Provenance: "catalog"},
		{ID: "caller-a-middle", Source: "caller_a", Target: "middle", Kind: "calls", Provenance: "catalog"},
		{ID: "caller-a-caller-z", Source: "caller_a", Target: "caller_z", Kind: "calls", Provenance: "catalog"},
		{ID: "other-leaf", Source: "other", Target: "leaf", Kind: "calls", Provenance: "catalog"},
	}
	s.Definitions = []snapshot.Definition{{OwnerID: "middle", SQL: strings.Repeat("/* <>&\"\\\t\u2028𐀀 */\n", 2048)}}
	s.CompleteEvidence()
	file := filepath.Join(t.TempDir(), "snapshot.json")
	if err := snapshot.Write(t.Context(), file, s); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, object string
		depth, paths int
	}{
		{"empty", "public.isolated()", 2, 0},
		{"small depth one", "public.middle()", 1, 2},
		{"small depth two", "public.middle()", 2, 3},
		{"repeated first hop", "public.leaf()", 2, 4},
	} {
		t.Run(tc.name, func(t *testing.T) {
			refs, err := s.QueryReferences(snapshot.ReferenceQuery{Object: tc.object, Depth: tc.depth, Direction: "incoming"})
			if err != nil || len(refs.Paths) != tc.paths {
				t.Fatalf("got %d paths, want %d, error %v", len(refs.Paths), tc.paths, err)
			}
			var want, got bytes.Buffer
			if err := json.NewEncoder(&want).Encode(refs); err != nil {
				t.Fatal(err)
			}
			args := []string{"refs", "--file", file, "--object", tc.object, "--depth", strconv.Itoa(tc.depth), "--json"}
			if err := run(t.Context(), args, &got, io.Discard); err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(got.Bytes(), want.Bytes()) {
				t.Errorf("JSON differs from standard encoder (got %d bytes, want %d)", got.Len(), want.Len())
			}
			writeErr := errors.New("stdout unavailable")
			if err := run(t.Context(), args, &failingOutput{err: writeErr}, io.Discard); !errors.Is(err, writeErr) {
				t.Errorf("immediate write failure: got %v, want %v", err, writeErr)
			}
			if tc.paths == 4 {
				if err := run(t.Context(), args, &failingOutput{writes: 1, err: writeErr}, io.Discard); !errors.Is(err, writeErr) {
					t.Errorf("midstream write failure: got %v, want %v", err, writeErr)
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
