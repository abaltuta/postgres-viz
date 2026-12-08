package snapshot

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"testing"
)

func TestSnapshotRoundTrip(t *testing.T) {
	s := evidenceSnapshot()
	s.Database = `Sales.😀"DB`
	s.Schemas.Exclude = []string{`schema\"`}
	s.Objects[0].Name = `a."b` + "\u2028"
	snippet := `SELECT '"\<&>'` + "\r\n"
	s.Definitions[0].SQL = "😀" + snippet
	start, end := 2, 2+len(snippet)
	s.Evidence = []Evidence{{ID: "ev", OwnerID: "view", RelationshipID: "rel", Provenance: "parsed", Snippet: snippet, Start: &start, End: &end}}
	for _, include := range [][]string{nil, {}} {
		s.Schemas.Include = include
		path := filepath.Join(t.TempDir(), "snapshot.pgviz.json")
		if err := Write(t.Context(), path, s); err != nil {
			t.Fatal(err)
		}
		raw, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		escaped := bytes.ReplaceAll(raw, []byte("😀"), []byte(`\uD83D\uDE00`))
		for _, data := range [][]byte{raw, escaped} {
			got, err := Read(data)
			if err != nil {
				t.Fatal(err)
			}
			if !reflect.DeepEqual(got, s) {
				t.Fatalf("snapshot changed after round trip\ngot  %+v\nwant %+v", got, s)
			}
		}
	}
}

func TestCatalogDependencyKind(t *testing.T) {
	s := evidenceSnapshot()
	s.Relationships[0].Kind = "depends-on"
	b, err := json.Marshal(s)
	if err != nil {
		t.Fatal(err)
	}
	got, err := Read(b)
	if err != nil {
		t.Fatal(err)
	}
	if got.Relationships[0].Kind != "depends-on" {
		t.Fatalf("got %+v", got.Relationships[0])
	}
}

func TestValidateIDKinds(t *testing.T) {
	for _, tc := range []struct {
		name string
		edit func(*Snapshot)
		want string
	}{
		{"valid", func(s *Snapshot) {}, ""},
		{"column duplicates object", func(s *Snapshot) { s.Columns[0].ID = "view" }, `invalid column "view"`},
		{"relationship duplicates column", func(s *Snapshot) { s.Relationships[0].ID = "col" }, `invalid relationship "col"`},
		{"relationship endpoint is a relationship", func(s *Snapshot) { s.Relationships[0].Target = "rel" }, `invalid relationship "rel"`},
		{"evidence duplicates relationship", func(s *Snapshot) { s.Evidence[0].ID = "rel" }, `invalid evidence "rel"`},
		{"evidence relationship is an object", func(s *Snapshot) { s.Evidence[0].RelationshipID = "view" }, `invalid evidence "ev"`},
		{"diagnostic owner is a column", func(s *Snapshot) { s.Diagnostics.Unresolved[0].OwnerID = "col" }, "invalid diagnostic owner"},
		{"diagnostic candidate is evidence", func(s *Snapshot) { s.Diagnostics.Unresolved[0].CandidateIDs = []string{"ev"} }, `unknown diagnostic candidate "ev"`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := evidenceSnapshot()
			s.Columns = []Column{{ID: "col", ObjectID: "table", Position: 1}}
			s.Evidence = []Evidence{{ID: "ev", OwnerID: "view", RelationshipID: "rel", Provenance: "catalog"}}
			s.Diagnostics.Unresolved = []Diagnostic{{OwnerID: "view", CandidateIDs: []string{"col", "table"}}}
			tc.edit(s)
			err := s.Validate()
			if tc.want == "" {
				if err != nil {
					t.Fatal(err)
				}
			} else if err == nil || err.Error() != tc.want {
				t.Fatalf("Validate = %v, want %q", err, tc.want)
			}
		})
	}
}

func TestValidateColumnPositions(t *testing.T) {
	first := Column{ID: "first", ObjectID: "table", Position: 1}
	second := Column{ID: "second", ObjectID: "table", Position: 2}
	duplicate := Column{ID: "duplicate", ObjectID: "table", Position: 1}
	for _, tc := range []struct {
		name    string
		columns []Column
		want    string
	}{
		{"sorted", []Column{first, second}, ""},
		{"reversed", []Column{second, first}, ""},
		{"adjacent duplicate", []Column{first, duplicate, second}, `invalid column "duplicate"`},
		{"separated duplicate", []Column{first, second, duplicate}, `invalid column "duplicate"`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := New("db", nil, nil)
			s.Objects = []Object{{ID: "table", Kind: "table"}}
			s.Columns = tc.columns
			err := s.Validate()
			if (err == nil && tc.want != "") || (err != nil && err.Error() != tc.want) {
				t.Fatalf("Validate = %v, want %q", err, tc.want)
			}
		})
	}
}

func TestValidateForeignKeyPositions(t *testing.T) {
	first := Relationship{ID: "first", Kind: "fk", ConstraintID: "fk", Source: "a1", Target: "b1", Position: 1, Provenance: "catalog"}
	second := Relationship{ID: "second", Kind: "fk", ConstraintID: "fk", Source: "a2", Target: "b2", Position: 2, Provenance: "catalog"}
	other := first
	other.ID, other.ConstraintID = "other", "other-fk"
	duplicate := first
	duplicate.ID = "duplicate"
	sparse := second
	sparse.Position = 3
	wrongTable := second
	wrongTable.Target = "c1"
	for _, tc := range []struct {
		name  string
		edges []Relationship
		want  string
	}{
		{"ordered", []Relationship{first, second}, ""},
		{"reversed", []Relationship{second, first}, ""},
		{"interleaved", []Relationship{second, other, first}, ""},
		{"sparse", []Relationship{first, sparse}, "missing foreign key position on fk"},
		{"ordered duplicate", []Relationship{first, other, duplicate}, `invalid foreign key mapping "fk"`},
		{"duplicate after gap", []Relationship{first, sparse, other, duplicate}, `invalid foreign key mapping "fk"`},
		{"mixed targets", []Relationship{first, wrongTable}, `invalid foreign key mapping "fk"`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := New("db", nil, nil)
			s.Objects = []Object{
				{ID: "a", Kind: "table"}, {ID: "b", Kind: "table"}, {ID: "c", Kind: "table"},
				{ID: "fk", Kind: "constraint", ParentID: "a"}, {ID: "other-fk", Kind: "constraint", ParentID: "a"},
			}
			s.Columns = []Column{
				{ID: "a1", ObjectID: "a", Position: 1}, {ID: "a2", ObjectID: "a", Position: 2},
				{ID: "b1", ObjectID: "b", Position: 1}, {ID: "b2", ObjectID: "b", Position: 2},
				{ID: "c1", ObjectID: "c", Position: 1},
			}
			s.Relationships = tc.edges
			err := s.Validate()
			if (err == nil && tc.want != "") || (err != nil && err.Error() != tc.want) {
				t.Fatalf("Validate = %v, want %q", err, tc.want)
			}
		})
	}
}

func TestWriteRejectsUnsafeIntegerPositions(t *testing.T) {
	unsafePosition, err := strconv.Atoi("9007199254740992")
	if err != nil {
		t.Skip("unsafe position is outside the native int range")
	}
	for _, position := range []struct {
		name string
		set  func(*Snapshot)
	}{
		{"column", func(s *Snapshot) {
			s.Columns = []Column{{ID: "col", ObjectID: "table", Position: unsafePosition}}
		}},
		{"relationship", func(s *Snapshot) {
			s.Relationships[0].Position = -unsafePosition
		}},
	} {
		t.Run(position.name, func(t *testing.T) {
			s := evidenceSnapshot()
			position.set(s)
			path := filepath.Join(t.TempDir(), "snapshot.pgviz.json")
			if err := Write(t.Context(), path, s); err == nil {
				t.Fatal("wrote a snapshot with an unsafe integer position")
			}
		})
	}
}

func TestExistingCapture(t *testing.T) {
	b, err := os.ReadFile("../../examples/routines/routines.pgviz.json")
	if err != nil {
		t.Fatal(err)
	}
	s, err := Read(b)
	if err != nil {
		t.Fatal(err)
	}
	if len(s.Objects) == 0 || len(s.Relationships) == 0 {
		t.Fatal("empty fixture")
	}
	s.Relationships[0].Target = "missing"
	b, err = json.Marshal(s)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = Read(b); err == nil {
		t.Fatal("accepted dangling endpoint")
	}
}

func TestReferencesFollowColumnAndOverload(t *testing.T) {
	b, err := os.ReadFile("../../examples/routines/routines.pgviz.json")
	if err != nil {
		t.Fatal(err)
	}
	s, err := Read(b)
	if err != nil {
		t.Fatal(err)
	}
	refs, err := s.References(`"ledger".entries."account_id"`, 2)
	if err != nil {
		t.Fatal(err)
	}
	if len(refs.Paths) != 2 || len(refs.Paths[1]) != 2 || refs.Paths[1][1].Kind != "calls" {
		t.Fatal("lost two-hop routine call")
	}
	proof := refs.Paths[1][1].Evidence
	if len(proof) != 1 || proof[0].Snippet != "FROM ledger.account_deltas(cutoff) AS d(account_key, delta)" ||
		proof[0].Start == nil || proof[0].End == nil {
		t.Fatalf("lost call-site evidence: %+v", proof)
	}
	sibling, err := s.References("ledger.pending.delta", 2)
	if err != nil || len(sibling.Paths) != 0 {
		t.Fatal("leaked sibling references", err)
	}
}

func TestQuotedIdentifiers(t *testing.T) {
	names, err := qualifiedColumn(` "Sales Ops"."a.b"."a""b" `)
	if err != nil || len(names) != 3 || names[0] != "Sales Ops" || names[1] != "a.b" || names[2] != "a\"b" {
		t.Fatal(names, err)
	}
	for _, bad := range []string{"", "a.b", "a.b.c.d", `a.b."c`} {
		if _, err := qualifiedColumn(bad); err == nil {
			t.Fatal("accepted", bad)
		}
	}
}

func TestInterruptedSavePreservesSnapshot(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, "example file.pgviz.json")
	s := New("old", nil, nil)
	if err := Write(context.Background(), path, s); err != nil {
		t.Fatal(err)
	}
	cancelCtx, cancel := context.WithCancel(context.Background())
	cancel()
	if err := Write(cancelCtx, path, New("new", nil, nil)); err == nil {
		t.Fatal("cancelled save succeeded")
	}
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	old, err := Read(b)
	if err != nil || old.Database != "old" {
		t.Fatal("lost previous snapshot", err)
	}
	files, _ := os.ReadDir(dir)
	if len(files) != 1 {
		t.Fatal("temporary output left behind")
	}
}
