package analysis

import "strings"

type rowtypeDecl struct {
	parts      []string
	start, end int
}

func declaredRowtype(tokens [][]int, word func(int) string, start int) *rowtypeDecl {
	if strings.EqualFold(word(start), "constant") {
		start++
	}
	end := start + 1
	parts := []string{word(start)}
	if word(end) == "." {
		parts = append(parts, word(end+1))
		end += 2
	}
	if word(end) != "%" || !strings.EqualFold(word(end+1), "rowtype") {
		return nil
	}
	return &rowtypeDecl{parts, tokens[start][0], tokens[end+1][1]}
}

// Without a server catalog the standalone PL parser treats a table%ROWTYPE
// declaration as scalar. Rewrite matching declarations, then use the parser's
// own record-parent links to validate fields against their lexical owners.
func (a *analyzer) retryRowtype(parseErr error, declarations map[datumKey][]*plDeclaration) (any, map[*plDeclaration]string, error) {
	body := a.r.Body
	offset := strings.Index(a.r.Definition, body)
	if body == "" || offset < 0 || offset != strings.LastIndex(a.r.Definition, body) {
		return nil, nil, parseErr
	}
	def := []byte(a.r.Definition)
	recovered := map[*plDeclaration]string{}
	for err := parseErr; err != nil; {
		field, ok := strings.CutSuffix(err.Error(), `" is not a known variable`)
		if !ok || !strings.HasPrefix(field, `"`) {
			break
		}
		before := len(recovered)
		for key, group := range declarations {
			// The error flattens quoted variable and field names, including
			// their dots. The reparsed record-parent links settle ownership.
			if !strings.HasPrefix(field[1:], key.name+".") {
				continue
			}
			for _, d := range group {
				typ := d.rowtype
				if typ == nil || recovered[d] != "" {
					continue
				}
				var parts []string
				for _, part := range typ.parts {
					parts = append(parts, folded(part))
				}
				ids := a.matches(a.relations, parts)
				if len(ids) != 1 {
					continue
				}
				recovered[d] = ids[0]
				span := def[offset+typ.start : offset+typ.end]
				for i := range span {
					if span[i] != '\n' && span[i] != '\r' {
						span[i] = ' '
					}
				}
				copy(span[len(span)-len("ROWTYPE"):], "record")
			}
		}
		if before == len(recovered) {
			break
		}
		var tree any
		tree, err = a.p.parse(string(def), true)
		if err == nil {
			return tree, recovered, nil
		}
	}
	return nil, nil, parseErr
}

func (a *analyzer) restoreRowtypes(f node, recovered map[*plDeclaration]string) bool {
	if len(recovered) == 0 {
		return true
	}
	relations := map[int]string{}
	for d, relation := range recovered {
		if d.datum == nil {
			return false
		}
		d.datum["datatype"] = node{"PLpgSQL_type": node{"typname": strings.Join(d.rowtype.parts, ".") + "%ROWTYPE"}}
		relations[num(d.datum, "dno")] = relation
	}
	for _, v := range items(f["datums"]) {
		field := child(v, "PLpgSQL_recfield")
		if rel, ok := relations[num(field, "recparentno")]; field != nil && ok {
			if _, n := a.base(rel).lookup(str(field, "fieldname")); n != 1 {
				return false
			}
		}
	}
	return true
}
