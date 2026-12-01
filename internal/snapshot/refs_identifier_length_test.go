package snapshot

import (
	"strings"
	"testing"
)

func TestReferencesIdentifierLength(t *testing.T) {
	schema := strings.Repeat("s", 63)
	table := strings.Repeat("t", 63)
	column := strings.Repeat("c", 62)
	s := New("test", nil, nil)
	s.Objects = []Object{{ID: "table", Kind: "table", Schema: schema, Name: table}}
	s.Columns = []Column{{ID: "column", ObjectID: "table", Name: column, Type: "integer", Position: 1}}
	for _, tc := range []struct{ name, selector string }{
		{"plain", strings.ToUpper(schema) + "q." + strings.ToUpper(table) + "q." + column + "éq"},
		{"quoted", `"` + schema + `q"."` + table + `q"."` + column + `éq"`},
		{"Unicode quoted", `U&"` + schema + `q".U&"` + table + `q".U&"` + column + `\00e9q"`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			refs, err := s.References(tc.selector, 1)
			if err != nil || refs.Column.ID != "column" {
				t.Fatalf("refs returned column %q and error %v", refs.Column.ID, err)
			}
		})
	}
}

func TestReferencesExactLongIdentifiers(t *testing.T) {
	schema := strings.Repeat("s", 63)
	table := strings.Repeat("t", 63)
	column := strings.Repeat("c", 63)
	s := New("test", nil, nil)
	s.Objects = []Object{
		{ID: "short-table", Kind: "table", Schema: schema, Name: table},
		{ID: "other-schema", Kind: "table", Schema: schema + "q", Name: "other"},
		{ID: "exact-table", Kind: "table", Schema: schema, Name: table + "q"},
		{ID: "long-table", Kind: "table", Schema: schema + "q", Name: table + "q"},
	}
	s.Columns = []Column{
		{ID: "short-column", ObjectID: "short-table", Name: column, Type: "integer", Position: 1},
		{ID: "column", ObjectID: "long-table", Name: column + `'"é`, Type: "integer", Position: 1},
		{ID: "clipped-column", ObjectID: "long-table", Name: column, Type: "integer", Position: 2},
	}
	for _, tc := range []struct{ name, selector string }{
		{"quoted", schema + "q." + table + `q."` + column + `'""é"`},
		{"Unicode quoted", `U&"` + schema + `q".U&"` + table + `q".U&"` + column + `'""!00e9" UESCAPE '!'`},
	} {
		t.Run(tc.name, func(t *testing.T) {
			refs, err := s.References(tc.selector, 1)
			if err != nil || refs.Column.ID != "column" {
				t.Fatalf("refs returned column %q and error %v", refs.Column.ID, err)
			}
		})
	}
	for _, selector := range []string{
		schema + "q." + table + "." + column,
		schema + "." + table + "q." + column,
	} {
		if _, err := s.References(selector, 1); err == nil {
			t.Errorf("refs resolved %q through a clipped schema or table", selector)
		}
	}
}
