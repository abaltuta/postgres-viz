package analysis

import (
	"cmp"
	"encoding/json"
	"slices"
	"strings"

	pg "github.com/pganalyze/pg_query_go/v6"
	pgquery "github.com/wasilibs/go-pgquery"
)

// Run the PostgreSQL lexer in the parser worker. Comments between name parts
// belong to the source span but do not participate in matching the syntax.
func columnTokens(sql string) (string, error) {
	scan, err := pgquery.Scan(sql)
	if err != nil {
		return "", err
	}
	var bounds [][2]int32
	for _, t := range scan.Tokens {
		if t.Token != pg.Token_SQL_COMMENT && t.Token != pg.Token_C_COMMENT {
			bounds = append(bounds, [2]int32{t.Start, t.End})
		}
	}
	b, err := json.Marshal(bounds)
	return string(b), err
}

func (a *analyzer) identifierSpan(pos int, parts []string, call bool) (int, int) {
	if a.columnTokens == nil {
		tree, _ := a.p.run(request{SQL: a.sql, ScanColumns: true})
		a.columnTokens = make([][2]int, 0, len(items(tree)))
		for _, v := range items(tree) {
			b := items(v)
			a.columnTokens = append(a.columnTokens, [2]int{int(b[0].(float64)), int(b[1].(float64))})
		}
	}
	ts := a.columnTokens
	i, ok := slices.BinarySearchFunc(ts, pos, func(t [2]int, p int) int { return cmp.Compare(t[0], p) })
	if !ok {
		return pos, pos
	}
	word := func(i int) string {
		if i < 0 || i >= len(ts) {
			return ""
		}
		return a.sql[ts[i][0]:ts[i][1]]
	}
	start := i
	for n, part := range parts {
		if n > 0 {
			// The raw tree locates (row).field and (label.row).field at
			// their first identifier. Include parentheses around the operand.
			if !call {
				for word(i) == ")" && word(start-1) == "(" {
					start--
					i++
				}
			}
			if word(i) != "." {
				return pos, pos
			}
			i++
		}
		raw := word(i)
		if len(raw) >= 3 && strings.EqualFold(raw[:3], `U&"`) {
			// The parsed field already contains the lexer's decoded name.
			i++
			if strings.EqualFold(word(i), "uescape") {
				i += 2
			}
		} else {
			if raw == "" || workerIdentifier(raw) != part {
				return pos, pos
			}
			i++
		}
	}
	if i <= start || i > len(ts) || (call && word(i) != "(") {
		return pos, pos
	}
	return ts[start][0], ts[i-1][1]
}
