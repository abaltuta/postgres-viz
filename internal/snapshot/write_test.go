package snapshot

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestWriteMatchesJSONEncoder(t *testing.T) {
	for _, s := range []*Snapshot{New("empty", nil, nil), snapshotWithLargeDefinitions(), snapshotWithLargeDetails()} {
		var want bytes.Buffer
		if err := json.NewEncoder(&want).Encode(s); err != nil {
			t.Fatal(err)
		}
		path := filepath.Join(t.TempDir(), "snapshot.pgviz.json")
		if err := Write(t.Context(), path, s); err != nil {
			t.Fatal(err)
		}
		got, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(got, want.Bytes()) {
			t.Fatalf("%s: snapshot differs from encoding/json at byte %d (got %d bytes, want %d)", s.Database, commonPrefixLength(got, want.Bytes()), len(got), want.Len())
		}
	}
}

func commonPrefixLength(a, b []byte) int {
	for i := range min(len(a), len(b)) {
		if a[i] != b[i] {
			return i
		}
	}
	return min(len(a), len(b))
}

func snapshotWithLargeDefinitions() *Snapshot {
	s := evidenceSnapshot()
	s.Database = "quoted\"\\<&>\r\n\xff"
	s.DatabaseIdentity = strings.Repeat("a", 64)
	s.Schemas = Filters{[]string{}, []string{"ignored"}}
	s.VisibleRelations = map[string]string{"capture only": "table"}
	s.Objects = append(s.Objects, Object{ID: "trigger", Kind: "trigger", ParentID: "table", Detail: "detail"})
	s.Columns = []Column{{ID: "column", ObjectID: "table", Name: "amount", Type: "integer", Position: 1}}
	s.Relationships[0].ConstraintID = "unused"
	s.Relationships[0].Position = -1
	zero := 0
	s.Evidence = []Evidence{
		{ID: "e1", RelationshipID: "rel", OwnerID: "view", Provenance: "catalog"},
		{ID: "e2", RelationshipID: "rel", OwnerID: "view", Provenance: "parsed", Snippet: "😀", Start: &zero, End: &zero},
	}
	s.Diagnostics.Warnings = []string{"warning\n\t"}
	s.Diagnostics.Unresolved = []Diagnostic{
		{OwnerID: "view", Identifier: "a", Reason: "unresolved", Snippet: "b", CandidateIDs: []string{"column"}},
		{OwnerID: "view", CandidateIDs: []string{}},
		{OwnerID: "view"},
	}
	for i := range 130 {
		id := fmt.Sprintf("function-%d", i)
		if i == 63 {
			id += "\"<&>\xff\u2029"
		}
		s.Objects = append(s.Objects, Object{ID: id, Schema: "public", Name: id + "()", Kind: "function"})
		sql := "SELECT 1"
		switch i {
		case 62:
			// A four-byte rune straddles the fragment boundary, followed by literal
			// U+FFFD, invalid UTF-8, and JSON escapes.
			sql = strings.Repeat("x", 16<<10-1) + "😀\uFFFD\xf0\x80\xff\u2028\u2029\"\\<&>\x00\a\b\f\t\n\r" + strings.Repeat("😀", 20<<10)
		case 63:
			// Continuation bytes alone must not extend a fragment indefinitely.
			sql = strings.Repeat("\x80", 129<<10)
		case 64, 65, 66:
			sql = strings.Repeat("x", textFragmentSize+i-65)
		case 70, 71, 72:
			sql = strings.Repeat("\n", 48<<10)
		case 129:
			sql = strings.Repeat("x", 64<<10)
		}
		s.Definitions = append(s.Definitions, Definition{OwnerID: id, SQL: sql})
	}
	return s
}

func snapshotWithLargeDetails() *Snapshot {
	s := New("large details", nil, nil)
	s.Objects = append(s.Objects, Object{
		ID: "table", Name: "table", Kind: "table",
		Detail: strings.Repeat("x", 16<<10-1) + "😀\uFFFD\xf0\x80\xff\u2028\u2029\"\\<&>\x00\a\b\f\t\n\r" + strings.Repeat("😀", 20<<10),
	})
	for i := range 4 {
		id := fmt.Sprintf("constraint-%d", i)
		detail := strings.Repeat("\n", 48<<10)
		if i == 2 {
			detail = strings.Repeat("\x80", 64<<10)
		}
		s.Objects = append(s.Objects, Object{ID: id, Schema: "public", Name: id, Kind: "constraint", ParentID: "table", Detail: detail})
	}
	s.Objects = append(s.Objects, Object{ID: "view", Kind: "view"})
	return s
}

func TestSnapshotJSONBoundsWritesAndReturnsWriterErrors(t *testing.T) {
	failure := errors.New("write failed")
	for _, s := range []*Snapshot{New("small", nil, nil), snapshotWithLargeDefinitions(), snapshotWithLargeDetails()} {
		w := snapshotTestWriter{maxBytes: 100 << 10}
		if err := writeSnapshotJSON(&w, s); err != nil {
			t.Fatalf("%s: %v", s.Database, err)
		}
		w = snapshotTestWriter{err: failure}
		if err := writeSnapshotJSON(&w, s); !errors.Is(err, failure) {
			t.Fatalf("%s: got %v, want %v", s.Database, err, failure)
		}
	}
	for _, s := range []*Snapshot{snapshotWithLargeDefinitions(), snapshotWithLargeDetails()} {
		w := snapshotTestWriter{maxBytes: 64 << 10, short: true}
		if err := writeSnapshotJSON(&w, s); !errors.Is(err, io.ErrShortWrite) {
			t.Fatalf("%s: got %v, want %v", s.Database, err, io.ErrShortWrite)
		}
	}
}

func TestSnapshotJSONBatchesShortText(t *testing.T) {
	s := New("short text", nil, nil)
	for i := range 5 {
		id := fmt.Sprintf("function-%d", i)
		text := strings.Repeat("\x00", 12<<10)
		s.Objects = append(s.Objects, Object{ID: id, Detail: text})
		s.Definitions = append(s.Definitions, Definition{OwnerID: id, SQL: text})
	}
	w := snapshotTestWriter{maxBytes: 100 << 10}
	if err := writeSnapshotJSON(&w, s); err != nil {
		t.Fatal(err)
	}
}

type snapshotTestWriter struct {
	maxBytes int
	err      error
	short    bool
}

func (w *snapshotTestWriter) Write(b []byte) (int, error) {
	if w.err != nil {
		return 0, w.err
	}
	if len(b) > w.maxBytes {
		if w.short {
			return len(b) - 1, nil
		}
		return 0, fmt.Errorf("wrote %d bytes in one call, limit %d", len(b), w.maxBytes)
	}
	return len(b), nil
}

func TestWriteCleansUpAfterRenameFailure(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "snapshot.pgviz.json")
	if err := os.Mkdir(path, 0700); err != nil {
		t.Fatal(err)
	}
	if err := Write(t.Context(), path, New("unused", nil, nil)); err == nil {
		t.Fatal("renaming a snapshot over a directory succeeded")
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 1 || entries[0].Name() != filepath.Base(path) || !entries[0].IsDir() {
		t.Fatalf("directory contents changed after rename failure: %v", entries)
	}
}

func TestWriteWithWarningsValidatesBeforeReportingWarnings(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "missing", "snapshot.pgviz.json")
	s := New("sample", nil, nil)
	s.Diagnostics.Warnings = []string{"first", "second"}
	var warnings bytes.Buffer

	s.Version = 0
	if err := WriteWithWarnings(t.Context(), path, s, &warnings); err == nil || err.Error() != "unsupported snapshot version 0" {
		t.Fatalf("expected validation error, got %v", err)
	}
	if warnings.Len() != 0 {
		t.Fatalf("reported warnings for an invalid snapshot: %q", warnings.String())
	}

	s.Version = 1
	if err := WriteWithWarnings(t.Context(), path, s, &warnings); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("expected file creation to fail, got %v", err)
	}
	if got := warnings.String(); got != "first\nsecond\n" {
		t.Fatalf("expected warnings before the write error, got %q", got)
	}
}
