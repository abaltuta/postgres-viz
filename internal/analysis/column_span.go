package analysis

import (
	"cmp"
	"encoding/json"
	"slices"
	"strings"

	pg "github.com/pganalyze/pg_query_go/v6"
	"postgres-viz/internal/pgquery"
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
	// callStatementSource can replace a.sql directly.
	if a.columnSource != a.sql {
		a.columnSource = a.sql
		a.columnSourcePlain = plainIdentifierSource(a.sql)
		a.columnTokens = nil
	}
	if a.columnTokens == nil && a.columnSourcePlain {
		if end, ok := plainIdentifierEnd(a.sql, pos, parts, call); ok {
			return pos, end
		}
	}
	return a.scannedIdentifierSpan(pos, parts, call)
}

func (a *analyzer) scannedIdentifierSpan(pos int, parts []string, call bool) (int, int) {
	if a.columnTokens == nil {
		tree, _ := a.p.run(request{SQL: a.sql, ScanColumns: true})
		a.columnTokens, _ = tree.([][2]int)
		if a.columnTokens == nil {
			a.columnTokens = [][2]int{}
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

// The source has already been parsed. Rule out syntax that could put identifier
// text inside a quote or comment, or make token boundaries depend on encoding.
func plainIdentifierSource(sql string) bool {
	for i := 0; i < len(sql); i++ {
		c := sql[i]
		switch {
		case c >= 0x7f || c == '\'' || c == '"' || c < ' ' && c != '\t' && c != '\n' && c != '\r':
			return false
		case c == '$':
			if i+1 == len(sql) || sql[i+1] < '0' || sql[i+1] > '9' {
				return false
			}
		case i+1 < len(sql) && (c == '-' && sql[i+1] == '-' || c == '/' && sql[i+1] == '*'):
			return false
		}
	}
	return true
}

func plainIdentifierEnd(sql string, pos int, parts []string, call bool) (int, bool) {
	if pos < 0 || pos >= len(sql) || len(parts) == 0 || pos > 0 && strings.IndexByte(" (\t\n\r,=;", sql[pos-1]) < 0 {
		return 0, false
	}
	end := pos
	for i, part := range parts {
		if i > 0 {
			if end == len(sql) || sql[end] != '.' {
				return 0, false
			}
			end++
		}
		if part == "" || len(part) >= maxIdentifierBytes || len(sql)-end < len(part) {
			return 0, false
		}
		for j := 0; j < len(part); j++ {
			c := part[j]
			raw := sql[end+j]
			if raw >= 'A' && raw <= 'Z' {
				raw += 'a' - 'A'
			}
			if c != raw || !(c >= 'a' && c <= 'z' || c == '_' || j > 0 && c >= '0' && c <= '9') {
				return 0, false
			}
		}
		end += len(part)
	}
	if call {
		return end, end < len(sql) && sql[end] == '('
	}
	return end, end == len(sql) || strings.IndexByte(" \t\r\n),=;:+-*/<>", sql[end]) >= 0
}
