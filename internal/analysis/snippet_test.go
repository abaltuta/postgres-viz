package analysis

import "testing"

func TestSnippetAtLineBoundaries(t *testing.T) {
	var a analyzer
	a.source("  😀\t a\n\n β ", 0, false)
	for _, tc := range []struct {
		location int
		want     string
	}{
		{0, "😀 a"},
		{3, "😀 a"}, // A byte within the emoji.
		{9, "😀 a"}, // The newline belongs to the preceding line.
		{10, ""},
		{11, "β"},
		{len(a.sql), "β"},
		{-1, ""},
		{len(a.sql) + 1, ""},
	} {
		if got := a.snippetAt(tc.location); got != tc.want {
			t.Errorf("snippet at byte %d = %q, want %q", tc.location, got, tc.want)
		}
	}

	a.snippetAt(0)
	a.sql = "new source" // callStatementSource can replace a.sql directly.
	if got := a.snippetAt(0); got != "new source" {
		t.Errorf("snippet after source replacement = %q, want %q", got, "new source")
	}
}
