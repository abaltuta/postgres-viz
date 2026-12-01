package analysis

import (
	"cmp"
	"slices"
	"strings"
)

type rowtypeDecl struct {
	parts      []string
	start, end int
	percent    bool
}

func declaredRowtype(tokens [][]int, word func(int) string, start int) *rowtypeDecl {
	if strings.EqualFold(word(start), "constant") {
		start++
	}
	if !plTypeIdent.MatchString(word(start)) {
		return nil
	}
	last := start
	parts := []string{folded(word(start))}
	if word(last+1) == "." && plTypeIdent.MatchString(word(last+2)) {
		parts = append(parts, folded(word(last+2)))
		last += 2
	}
	percent := word(last+1) == "%" && strings.EqualFold(word(last+2), "rowtype")
	if percent {
		last += 2
	}
	switch asciiLower(word(last + 1)) {
	case ";", ":", "=", "default", "not":
		return &rowtypeDecl{parts, tokens[start][0], tokens[last][1], percent}
	}
	return nil
}

func (a *analyzer) declaredRowRelation(typ *rowtypeDecl) string {
	if typ.percent {
		if ids := a.matches(a.relations, typ.parts); len(ids) == 1 {
			return ids[0]
		}
		return ""
	}
	id := a.namedRowRelation(typ.parts)
	if id == "" || len(typ.parts) == 2 || a.r.Body[typ.start] == '"' {
		return id
	}
	// SQL type aliases such as int can have the same spelling as a row
	// type but resolve to a different canonical name in the grammar.
	tree, err := a.p.parse("SELECT NULL::"+a.r.Body[typ.start:typ.end], false)
	if err != nil {
		return ""
	}
	stmt := statements(tree)[0]
	targets := items(child(stmt, "stmt", "SelectStmt")["targetList"])
	cast := child(targets[0], "ResTarget", "val", "TypeCast", "typeName")
	if !slices.Equal(names(cast["names"]), typ.parts) {
		return ""
	}
	return id
}

func (a *analyzer) namedRowRelation(parts []string) string {
	if a.s.RowtypeRelations == nil {
		if ids := a.matches(a.relations, parts); len(ids) == 1 {
			return ids[0]
		}
		return ""
	}
	schemas := a.s.RowtypeRelations[last(parts)]
	if len(parts) == 2 {
		return schemas[parts[0]]
	}
	if a.r.SearchPath == nil {
		if len(schemas) == 1 {
			for _, id := range schemas {
				return id
			}
		}
		return ""
	}
	for _, schema := range a.lookupPath() {
		if schema == "$user" || schema == "pg_temp" {
			return ""
		}
		if id, exists := schemas[schema]; exists {
			return id
		}
	}
	return ""
}

// Without a server catalog the standalone PL parser treats table row types
// as scalar. Rewrite matching declarations, then use the parser's
// own record-parent links to validate fields against their lexical owners.
func (a *analyzer) retryRowtype(parseErr error, declarations map[datumKey][]*plDeclaration) (any, map[*plDeclaration]string, error) {
	body := a.r.Body
	offset := strings.Index(a.r.Definition, body)
	if body == "" || offset < 0 || offset != strings.LastIndex(a.r.Definition, body) {
		return nil, nil, parseErr
	}
	recovered := map[*plDeclaration]string{}
	var edits []*rowtypeDecl
	for err := parseErr; err != nil; {
		field, ok := strings.CutSuffix(err.Error(), `" is not a known variable`)
		if !ok || !strings.HasPrefix(field, `"`) {
			break
		}
		before := len(edits)
		for _, group := range declarations {
			for _, d := range group {
				typ := d.rowtype
				if typ == nil || recovered[d] != "" {
					continue
				}
				// The parser flattens identifiers in the error. A qualified
				// spelling must match the declaring block, and the reparse
				// resolves the actual record and validates its field.
				if !strings.HasPrefix(field[1:], d.name+".") &&
					(d.label == "" || !strings.HasPrefix(field[1:], d.label+"."+d.name+".")) {
					continue
				}
				id := a.declaredRowRelation(typ)
				if id == "" {
					continue
				}
				recovered[d] = id
				edits = append(edits, typ)
			}
		}
		if before == len(edits) {
			break
		}
		var tree any
		tree, err = a.p.parse(rewriteRowtypeDeclarations(a.r.Definition, offset, edits), true)
		if err == nil {
			return tree, recovered, nil
		}
	}
	return nil, nil, parseErr
}

func rewriteRowtypeDeclarations(definition string, offset int, edits []*rowtypeDecl) string {
	slices.SortFunc(edits, func(a, b *rowtypeDecl) int { return cmp.Compare(a.start, b.start) })
	var def strings.Builder
	end := 0
	for _, typ := range edits {
		start := offset + typ.start
		def.WriteString(definition[end:start])
		def.WriteString("record")
		end = offset + typ.end
		// Parser lines still refer to the original body. Expression offsets
		// are derived from that body, so the replacement can widen a type.
		for _, c := range definition[start:end] {
			if c == '\n' || c == '\r' {
				def.WriteRune(c)
			}
		}
	}
	def.WriteString(definition[end:])
	return def.String()
}

func (a *analyzer) restoreRowtypes(f node, recovered map[*plDeclaration]string) bool {
	if len(recovered) == 0 {
		return true
	}
	relations := map[int]string{}
	datums := items(f["datums"])
	for d, relation := range recovered {
		if d.datum == nil {
			return false
		}
		no := num(d.datum, "dno")
		if rec := child(datums[no], "PLpgSQL_rec"); rec == nil || str(rec, "refname") != d.name {
			return false
		}
		relations[no] = relation
	}
	for _, v := range datums {
		field := child(v, "PLpgSQL_recfield")
		if rel, ok := relations[num(field, "recparentno")]; field != nil && ok {
			if _, n := a.base(rel).lookup(str(field, "fieldname")); n != 1 {
				return false
			}
		}
	}
	for d, relation := range recovered {
		d.rowRelation = relation
	}
	return true
}
