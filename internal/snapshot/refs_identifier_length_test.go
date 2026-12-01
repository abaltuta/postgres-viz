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
	s.Objects = []Object{
		{ID: "table", Kind: "table", Schema: schema, Name: table},
		{ID: "routine", Kind: "function", Schema: schema, Name: "f(" + strings.Repeat("x", 63) + " integer)"},
	}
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

func TestReferencesRejectClippedMissOnLongIdentifierServer(t *testing.T) {
	schema := strings.Repeat("s", 63)
	table := strings.Repeat("t", 63)
	column := strings.Repeat("c", 63)
	suffix := strings.Repeat("é", 14)
	for _, kind := range []string{"schema", "table", "column"} {
		t.Run(kind, func(t *testing.T) {
			s := New("test", nil, nil)
			s.Objects = []Object{{ID: "short-table", Kind: "table", Schema: schema, Name: table}}
			s.Columns = []Column{{ID: "short-column", ObjectID: "short-table", Name: column, Type: "integer", Position: 1}}
			longSchema, longTable, longColumn := schema, table, column
			switch kind {
			case "schema":
				longSchema += suffix
			case "table":
				longTable += suffix
			case "column":
				longColumn += suffix
			}
			owner := "short-table"
			if kind != "column" {
				owner = "exact-table"
				s.Objects = append(s.Objects, Object{ID: owner, Kind: "table", Schema: longSchema, Name: longTable})
			}
			s.Columns = append(s.Columns, Column{ID: "exact-column", ObjectID: owner, Name: longColumn, Type: "integer", Position: 2})
			exact := strings.Join([]string{longSchema, longTable, longColumn}, ".")
			if refs, err := s.References(exact, 1); err != nil || refs.Column.ID != "exact-column" {
				t.Fatalf("refs returned column %q and error %v for the exact selector", refs.Column.ID, err)
			}
			for _, selector := range []string{schema + "typo." + table + "." + column, schema + "." + table + "typo." + column, schema + "." + table + "." + column + "typo"} {
				if _, err := s.References(selector, 1); err == nil {
					t.Errorf("refs resolved clipped miss %q", selector)
				}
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

func TestReferencesRejectClippedMissWithLongAuxiliaryIdentifier(t *testing.T) {
	column := strings.Repeat("c", 63)
	// This name is 33 characters but 66 bytes.
	name := strings.Repeat("é", 33)
	for _, kind := range []string{"index", "constraint", "trigger", "policy", "function", "procedure"} {
		t.Run(kind, func(t *testing.T) {
			s := New("test", nil, nil)
			object := Object{ID: "auxiliary", Kind: kind, Schema: "public", Name: name}
			label := `public."` + name + `"`
			switch kind {
			case "constraint", "trigger", "policy":
				object.ParentID = "table"
				label = `public.orders."` + name + `"`
			case "index":
				object.ParentID = "table"
			case "function", "procedure":
				// Raw routine names can themselves contain quotes and parentheses.
				raw := name + `("x`
				args := `("arg)" numeric(10,2))`
				object.Name = raw + args
				label = `public."` + name + `(""x"` + args
			}
			s.Objects = []Object{
				{ID: "table", Kind: "table", Schema: "public", Name: "orders"},
				object,
			}
			s.Columns = []Column{{ID: "column", ObjectID: "table", Name: column, Type: "integer", Position: 1}}
			if refs, err := s.ObjectReferences(label, 1); err != nil || refs.Object.ID != object.ID {
				t.Fatalf("refs returned object %q and error %v for the exact label", refs.Object.ID, err)
			}
			selector := "public.orders." + column
			if refs, err := s.References(selector, 1); err != nil || refs.Column.ID != "column" {
				t.Fatalf("refs returned column %q and error %v for the exact selector", refs.Column.ID, err)
			}
			if _, err := s.References(selector+"typo", 1); err == nil {
				t.Error("refs resolved clipped miss")
			}
		})
	}
}

func TestReferencesDatabaseIdentifierLength(t *testing.T) {
	column := strings.Repeat("c", 63)
	selector := "public.orders." + column
	for _, tc := range []struct {
		name, database string
		clips          bool
	}{
		{"default length", strings.Repeat("é", 31) + "d", true},
		{"long database name", strings.Repeat("é", 32), false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := New(tc.database, nil, nil)
			s.Objects = []Object{{ID: "table", Kind: "table", Schema: "public", Name: "orders"}}
			s.Columns = []Column{{ID: "column", ObjectID: "table", Name: column, Type: "integer", Position: 1}}
			if refs, err := s.References(selector, 1); err != nil || refs.Column.ID != "column" {
				t.Fatalf("refs returned column %q and error %v for the exact selector", refs.Column.ID, err)
			}
			refs, err := s.References(selector+"x", 1)
			if tc.clips && (err != nil || refs.Column.ID != "column") {
				t.Errorf("refs returned column %q and error %v for a selector clipped by default", refs.Column.ID, err)
			} else if !tc.clips && err == nil {
				t.Errorf("refs resolved clipped miss to column %q", refs.Column.ID)
			}
		})
	}
}

func TestReferencesTypeIdentifierLength(t *testing.T) {
	column := strings.Repeat("c", 63)
	selector := "public.orders." + column
	for _, tc := range []struct {
		name, columnType, args string
		clips                  bool
	}{
		{name: "column domain", columnType: "billing." + strings.Repeat("domain", 14)},
		{name: "routine domain", args: "first integer, INOUT amount billing." + strings.Repeat("domain", 14) + "[]"},
		{name: "multibyte quoted name", columnType: `billing."` + strings.Repeat("é", 32) + `"[]`},
		{name: "escaped name is 64 decoded bytes", columnType: `U&"` + strings.Repeat(`!00e9`, 32) + `" UESCAPE '!'.domain`},
		{name: "escaped name is 62 decoded bytes", columnType: `billing.U&"` + strings.Repeat(`\00e9`, 31) + `"`, clips: true},
		{name: "doubled quote makes 64 decoded bytes", args: `"a)b" billing."` + strings.Repeat("x", 63) + `"""`},
		{name: "doubled quote makes 63 decoded bytes", columnType: `billing."` + strings.Repeat("x", 62) + `"""`, clips: true},
		{name: "qualified short names", columnType: strings.Repeat("s", 38) + "." + strings.Repeat("t", 38), clips: true},
		{name: "multiple short arguments", args: strings.Repeat("a", 30) + " integer, " + strings.Repeat("b", 30) + " text", clips: true},
		{name: "column type modifier", columnType: `billing.money('` + strings.Repeat("x", 85) + `')`, clips: true},
		{name: "routine type modifier", args: `arg billing.money("` + strings.Repeat("x", 85) + `")`, clips: true},
		{name: "routine type modifier string", args: `arg billing.money(')` + strings.Repeat("x", 85) + `')`, clips: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := New("test", nil, nil)
			s.Objects = []Object{
				{ID: "table", Kind: "table", Schema: "public", Name: "orders"},
				{ID: "routine", Kind: "function", Schema: "public", Name: "consume(" + tc.args + ")"},
			}
			s.Columns = []Column{{ID: "column", ObjectID: "table", Name: column, Type: "integer", Position: 1}}
			if tc.columnType != "" {
				s.Columns = append(s.Columns, Column{ID: "domain", ObjectID: "table", Name: "amount", Type: tc.columnType, Position: 2})
			}
			if err := s.Validate(); err != nil {
				t.Fatal(err)
			}
			if refs, err := s.References(selector, 1); err != nil || refs.Column.ID != "column" {
				t.Fatalf("refs returned column %q and error %v for the exact selector", refs.Column.ID, err)
			}
			refs, err := s.References(selector+"x", 1)
			if tc.clips && (err != nil || refs.Column.ID != "column") {
				t.Errorf("refs returned column %q and error %v for a selector clipped by default", refs.Column.ID, err)
			} else if !tc.clips && err == nil {
				t.Errorf("refs resolved clipped miss to column %q", refs.Column.ID)
			}
		})
	}
}
