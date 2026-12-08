package analysis

import (
	"strings"
	"testing"
)

func TestIdentifierSpanMatchesScanner(t *testing.T) {
	p := &parser{ctx: t.Context()}
	defer p.close()
	long := strings.Repeat("a", 64)
	for _, tc := range []struct {
		name, sql, at string
		parts         []string
		call, fast    bool
	}{
		{"start", "a", "a", []string{"a"}, false, true},
		{"qualified", "SELECT rel.a::int", "rel.a", []string{"rel", "a"}, false, true},
		{"call with parameter", "SELECT app.fn($1)", "app.fn", []string{"app", "fn"}, true, true},
		{"quoted", `SELECT "a"`, `"a"`, []string{"a"}, false, false},
		{"dollar string", "SELECT $$ rel.a $$, rel.a", "rel.a", []string{"rel", "a"}, false, false},
		{"dollar identifier", "SELECT rel$1.a", "rel$1", []string{"rel$1", "a"}, false, false},
		{"line comment", "SELECT rel -- comment\n.a", "rel", []string{"rel", "a"}, false, false},
		{"block comment", "SELECT rel /* comment */ .a", "rel", []string{"rel", "a"}, false, false},
		{"non-ASCII", "SELECT π.a", "π", []string{"π", "a"}, false, false},
		{"uppercase", "SELECT REL.a", "REL", []string{"rel", "a"}, false, true},
		{"mixed case call", "SELECT App.Fn_2($1)", "App", []string{"app", "fn_2"}, true, true},
		{"uppercase identifier prefix", "SELECT AB", "AB", []string{"a"}, false, false},
		{"quoted uppercase", `SELECT "REL".a`, `"REL"`, []string{"REL", "a"}, false, false},
		{"parenthesized", "SELECT (rel).a", "rel", []string{"rel", "a"}, false, false},
		{"spaced call", "SELECT rel.fn ()", "rel", []string{"rel", "fn"}, true, false},
		{"truncated", "SELECT " + long, long, []string{long[:63]}, false, false},
		{"middle of token", "SELECT ba", "a", []string{"a"}, false, false},
		{"identifier prefix", "SELECT ab", "a", []string{"a"}, false, false},
		{"missing position", "SELECT a", "missing", []string{"a"}, false, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			pos := strings.Index(tc.sql, tc.at)
			ref := analyzer{p: p, sql: tc.sql}
			wantLeft, wantRight := ref.scannedIdentifierSpan(pos, tc.parts, tc.call)
			a := analyzer{p: p, sql: tc.sql}
			before := p.count
			left, right := a.identifierSpan(pos, tc.parts, tc.call)
			if left != wantLeft || right != wantRight {
				t.Errorf("span = [%d, %d), scanner returned [%d, %d)", left, right, wantLeft, wantRight)
			}
			if skipped := p.count == before; skipped != tc.fast {
				t.Errorf("skipped scanner = %t, want %t", skipped, tc.fast)
			}
		})
	}
}

func TestIdentifierSpanSourceChange(t *testing.T) {
	p := &parser{ctx: t.Context()}
	defer p.close()
	a := analyzer{p: p}
	a.source(`"previous"`, 0, false)
	a.identifierSpan(0, []string{"previous"}, false)
	a.sql = "rel.a" // callStatementSource can replace a.sql directly.
	if start, end := a.identifierSpan(0, []string{"rel", "a"}, false); start != 0 || end != len(a.sql) {
		t.Fatalf("span after replacing scanned source = [%d, %d)", start, end)
	}
	a.source(`rel . "b"`, 0, false)
	if start, end := a.identifierSpan(0, []string{"rel", "b"}, false); start != 0 || end != len(a.sql) {
		t.Fatalf("span after replacing plain source = [%d, %d)", start, end)
	}
}
