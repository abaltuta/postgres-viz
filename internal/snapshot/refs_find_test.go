package snapshot

import (
	"slices"
	"testing"
)

func TestFindUnicodeCaseFolding(t *testing.T) {
	s := New("test", nil, nil)
	s.Objects = []Object{
		{ID: "a", Kind: "table", Schema: "public", Name: "ᎠᏰ"},
		{ID: "b", Kind: "table", Schema: "public", Name: "ꭱᏹ"},
		{ID: "g", Kind: "table", Schema: "public", Name: "Straße"},
	}
	s.Columns = []Column{{ID: "c", ObjectID: "g", Name: "ΟΣ", Type: "text", Position: 1}}
	for _, tc := range []struct {
		query string
		want  []Match
	}{
		{"ꭰ", []Match{{"table", `public."ᎠᏰ"`}}},
		{"ᏸ", []Match{{"table", `public."ᎠᏰ"`}}},
		{"Ꭱ", []Match{{"table", `public."ꭱᏹ"`}}},
		{"Ᏹ", []Match{{"table", `public."ꭱᏹ"`}}},
		{"STRASSE", []Match{{"table", `public."Straße"`}, {"column", `public."Straße"."ΟΣ"`}}},
		{"οσ", []Match{{"column", `public."Straße"."ΟΣ"`}}},
	} {
		t.Run(tc.query, func(t *testing.T) {
			got := s.Find(tc.query)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("Find(%q) = %v, want %v", tc.query, got, tc.want)
			}
		})
	}
}
