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

func TestFindRawNamesKeepEscapedSelectors(t *testing.T) {
	s := New("test", nil, nil)
	s.Objects = []Object{
		{ID: "a", Kind: "table", Schema: "public", Name: `É"tage`},
		{ID: "b", Kind: "view", Schema: "public", Name: `É"tage`},
	}
	s.Columns = []Column{{ID: "c", ObjectID: "a", Name: `Ma"ße`}}

	for _, tc := range []struct {
		query string
		want  []Match
	}{
		{`é"TAGE`, []Match{{"table", `@id:"a"`}, {"view", `@id:"b"`}}},
		{`É""tage`, []Match{{"table", `@id:"a"`}, {"view", `@id:"b"`}, {"column", `public."É""tage"."Ma""ße"`}}},
		{`MA"SSE`, []Match{{"column", `public."É""tage"."Ma""ße"`}}},
	} {
		if got := s.Find(tc.query); !slices.Equal(got, tc.want) {
			t.Errorf("Find(%q) = %v, want %v", tc.query, got, tc.want)
		}
	}
}
