package snapshot

import (
	"cmp"
	"fmt"
	"io"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"unicode/utf8"

	pg "github.com/pganalyze/pg_query_go/v6"
	"golang.org/x/text/cases"
	"postgres-viz/internal/pgquery"
)

const sqlWhitespace = " \t\n\r\f\v"

// Parse a SQL name one identifier at a time so quoted dots stay in the name.
func qualifiedColumn(input string) ([]string, error) {
	var names []string
	if !utf8.ValidString(input) || strings.ContainsRune(input, 0) {
		return nil, fmt.Errorf("--column expects a SQL-qualified schema.table.column")
	}
	text := strings.Trim(input, sqlWhitespace)
	for len(text) > 0 {
		var name strings.Builder
		if text[0] == '"' {
			text = text[1:]
			closed := false
			for len(text) > 0 {
				i := strings.IndexByte(text, '"')
				if i < 0 {
					break
				}
				name.WriteString(text[:i])
				text = text[i+1:]
				if !strings.HasPrefix(text, "\"") {
					closed = true
					break
				}
				name.WriteByte('"')
				text = text[1:]
			}
			if !closed {
				break
			}
		} else if strings.HasPrefix(text, `U&"`) || strings.HasPrefix(text, `u&"`) {
			decoded, end := unicodeIdentifier(text)
			if end == 0 {
				break
			}
			name.WriteString(decoded)
			text = text[end:]
		} else {
		unquoted:
			for len(text) > 0 {
				c := text[0]
				switch {
				case c >= 'A' && c <= 'Z':
					name.WriteByte(c + ('a' - 'A'))
				case c >= 'a' && c <= 'z', c == '_', c >= utf8.RuneSelf,
					name.Len() > 0 && (c >= '0' && c <= '9' || c == '$'):
					name.WriteByte(c)
				default:
					break unquoted
				}
				text = text[1:]
			}
		}
		if name.Len() == 0 {
			break
		}
		names = append(names, name.String())
		text = strings.Trim(text, sqlWhitespace)
		if text == "" && len(names) == 3 {
			return names, nil
		}
		if !strings.HasPrefix(text, ".") {
			break
		}
		text = strings.Trim(text[1:], sqlWhitespace)
	}
	return nil, fmt.Errorf("--column expects a SQL-qualified schema.table.column")
}

func unicodeIdentifier(text string) (string, int) {
	scanned, err := pgquery.Scan(text)
	if err != nil || len(scanned.Tokens) == 0 || scanned.Tokens[0].Token != pg.Token_UIDENT {
		return "", 0
	}
	tokens := scanned.Tokens
	identifierEnd := tokens[0].End
	end := identifierEnd
	if len(tokens) > 1 && tokens[1].Token == pg.Token_UESCAPE {
		if len(tokens) < 3 || tokens[2].Token != pg.Token_SCONST {
			return "", 0
		}
		end = tokens[2].End
	}
	// Unicode string literals use the same escapes without clipping the decoded name.
	body := strings.ReplaceAll(text[3:identifierEnd-1], `""`, `"`)
	body = strings.ReplaceAll(body, "'", "''")
	tree, err := pgquery.Parse("SELECT U&'" + body + "'" + text[identifierEnd:end])
	if err != nil {
		return "", 0
	}
	target := tree.Stmts[0].Stmt.GetSelectStmt().TargetList[0].GetResTarget()
	return target.Val.GetAConst().GetSval().GetSval(), int(end)
}

// PostgreSQL's default NAMEDATALEN is 64 including the trailing NUL.
const defaultIdentifierLimit = 63

func clipIdentifier(name string) string {
	if len(name) <= defaultIdentifierLimit {
		return name
	}
	end := defaultIdentifierLimit
	for !utf8.RuneStart(name[end]) {
		end--
	}
	return name[:end]
}

func (s *Snapshot) hasLongPhysicalIdentifier() bool {
	if len(s.Database) > defaultIdentifierLimit {
		return true
	}
	for _, o := range s.Objects {
		if len(o.Schema) > defaultIdentifierLimit {
			return true
		}
		name := o.Name
		if o.Kind == "function" || o.Kind == "procedure" {
			start := routineSignatureStart(name)
			if len(name[start:]) > defaultIdentifierLimit && hasLongTypeIdentifier(name[start:], true) {
				return true
			}
			name = name[:start]
		}
		if len(name) > defaultIdentifierLimit {
			return true
		}
	}
	return slices.ContainsFunc(s.Columns, func(c Column) bool {
		return len(c.Name) > defaultIdentifierLimit ||
			len(c.Type) > defaultIdentifierLimit && hasLongTypeIdentifier(c.Type, false)
	})
}

func hasLongTypeIdentifier(spelling string, signature bool) bool {
	sql := "SELECT CAST(NULL AS " + spelling + ")"
	if signature {
		sql = "CREATE FUNCTION f" + spelling + " RETURNS integer LANGUAGE sql AS 'SELECT 1'"
	}
	tree, err := pgquery.Parse(sql)
	if err != nil || len(tree.Stmts) != 1 {
		return false
	}
	stmt := tree.Stmts[0].Stmt
	var names []*pg.TypeName
	if signature {
		for _, arg := range stmt.GetCreateFunctionStmt().GetParameters() {
			names = append(names, arg.GetFunctionParameter().GetArgType())
		}
	} else if targets := stmt.GetSelectStmt().GetTargetList(); len(targets) == 1 {
		names = append(names, targets[0].GetResTarget().GetVal().GetTypeCast().GetTypeName())
	}
	if len(names) == 0 {
		return false
	}
	scan, err := pgquery.Scan(sql)
	if err != nil {
		return false
	}
	// Use the parse tree for each type's position and the original token bytes
	// for length. Parsed names have already been truncated by the default lexer.
	tokens := scan.Tokens
	for _, name := range names {
		if name == nil || name.PctType {
			continue
		}
		i, found := slices.BinarySearchFunc(tokens, name.Location, func(token *pg.ScanToken, location int32) int {
			return cmp.Compare(token.Start, location)
		})
		for found && i < len(tokens) {
			token := tokens[i]
			raw := sql[token.Start:token.End]
			i++
			switch token.Token {
			case pg.Token_IDENT:
				if len(raw) > defaultIdentifierLimit {
					if raw[0] == '"' {
						raw = strings.ReplaceAll(raw[1:len(raw)-1], `""`, `"`)
					}
					if len(raw) > defaultIdentifierLimit {
						return true
					}
				}
			case pg.Token_UIDENT:
				decoded, end := unicodeIdentifier(sql[token.Start:])
				if len(decoded) > defaultIdentifierLimit {
					return true
				}
				for i < len(tokens) && int(tokens[i].Start-token.Start) < end {
					i++
				}
			}
			if i >= len(tokens) || sql[tokens[i].Start:tokens[i].End] != "." {
				break
			}
			i++
		}
	}
	return false
}

type ReferenceEvidence struct {
	Evidence
	Definition string `json:"definition,omitempty"`
}
type Hop struct {
	Relationship
	SourceName string              `json:"sourceName"`
	TargetName string              `json:"targetName"`
	Evidence   []ReferenceEvidence `json:"evidence"`
	Definition string              `json:"definition,omitempty"`
}
type References struct {
	Database  string  `json:"database"`
	Column    Column  `json:"column,omitzero"`
	Object    Object  `json:"object,omitzero"`
	Paths     [][]Hop `json:"paths"`
	direction string
}

var plainReferenceIdentifier = regexp.MustCompile(`^[a-z_][a-z0-9_$]*$`)

func referenceIdentifier(name string) string {
	if plainReferenceIdentifier.MatchString(name) {
		return name
	}
	return `"` + strings.ReplaceAll(name, `"`, `""`) + `"`
}

func routineReferenceName(name string) string {
	start := routineSignatureStart(name)
	return referenceIdentifier(name[:start]) + name[start:]
}

func routineSignatureStart(name string) int {
	// Snapshots store the raw name followed by SQL-formatted identity arguments.
	// Walk back from the closing parenthesis because the raw name can contain any character.
	if !strings.HasSuffix(name, ")") {
		return len(name)
	}
	depth := 1
	var quote byte
	for i := len(name) - 2; i >= 0; i-- {
		switch {
		case name[i] == quote:
			quote = 0
		case quote != 0:
		case name[i] == '"' || name[i] == '\'':
			quote = name[i]
		case name[i] == ')':
			depth++
		case name[i] == '(':
			depth--
			if depth == 0 {
				return i
			}
		}
	}
	return len(name)
}

type ReferenceQuery struct {
	Column, Object string
	Depth          int
	Direction      string
}

func (s *Snapshot) References(selector string, depth int) (References, error) {
	return s.QueryReferences(ReferenceQuery{Column: selector, Depth: depth, Direction: "incoming"})
}

// ObjectReferences follows edges to the object named by its selector.
func (s *Snapshot) ObjectReferences(selector string, depth int) (References, error) {
	return s.QueryReferences(ReferenceQuery{Object: selector, Depth: depth, Direction: "incoming"})
}

// ObjectIDSelectorPrefix starts an ID selector and cannot begin an object label.
const ObjectIDSelectorPrefix = "@id:"

type Match struct {
	Kind     string
	Selector string
}

func (s *Snapshot) Find(term string) []Match {
	labels, _ := s.referenceLabels()
	objectLabelCounts := make(map[string]int, len(s.Objects))
	for _, o := range s.Objects {
		objectLabelCounts[labels[o.ID]]++
	}
	fold := cases.Fold()
	foldSearch := func(value string) string {
		// Cherokee case folds to uppercase. x/text can leave lowercase output.
		return strings.Map(func(r rune) rune {
			switch {
			case r >= 0x13F8 && r <= 0x13FD:
				return r - (0x13F8 - 0x13F0)
			case r >= 0xAB70 && r <= 0xABBF:
				return r - (0xAB70 - 0x13A0)
			default:
				return r
			}
		}, fold.String(value))
	}
	term = foldSearch(term)
	contains := func(label, name string) bool {
		return strings.Contains(foldSearch(label), term) || strings.Contains(foldSearch(name), term)
	}
	var matches []Match
	for _, o := range s.Objects {
		label := labels[o.ID]
		if contains(label, o.Name) {
			selector := label
			if objectLabelCounts[label] > 1 {
				selector = ObjectIDSelectorPrefix + strconv.Quote(o.ID)
			}
			matches = append(matches, Match{o.Kind, selector})
		}
	}
	for _, c := range s.Columns {
		if label := labels[c.ID]; contains(label, c.Name) {
			matches = append(matches, Match{"column", label})
		}
	}
	slices.SortFunc(matches, func(a, b Match) int {
		if a.Selector == b.Selector {
			return strings.Compare(a.Kind, b.Kind)
		}
		return strings.Compare(a.Selector, b.Selector)
	})
	return matches
}

func (s *Snapshot) QueryReferences(q ReferenceQuery) (References, error) {
	if (q.Column == "") == (q.Object == "") {
		return References{}, fmt.Errorf("refs requires exactly one of --column or --object")
	}
	if q.Direction != "incoming" && q.Direction != "outgoing" {
		return References{}, fmt.Errorf("--direction must be incoming or outgoing")
	}
	if q.Depth != 1 && q.Depth != 2 {
		return References{}, fmt.Errorf("--depth must be 1 or 2")
	}
	selector := q.Object
	var columnNames []string
	if q.Column != "" {
		selector = q.Column
		var err error
		columnNames, err = qualifiedColumn(selector)
		if err != nil {
			return References{}, err
		}
	}
	labels, owners := s.referenceLabels()
	result := References{Database: s.Database, Paths: [][]Hop{}, direction: q.Direction}
	var endpoint string
	if columnNames == nil {
		if quotedID, ok := strings.CutPrefix(selector, ObjectIDSelectorPrefix); ok {
			id, err := strconv.Unquote(quotedID)
			if err != nil || id == "" {
				return References{}, fmt.Errorf("invalid object ID selector")
			}
			result.Object = owners[id]
			endpoint = result.Object.ID
		} else {
			for _, o := range s.Objects {
				if labels[o.ID] != selector {
					continue
				}
				if endpoint != "" {
					return References{}, fmt.Errorf("ambiguous object label %q (%s and %s)", selector, result.Object.Kind, o.Kind)
				}
				endpoint, result.Object = o.ID, o
			}
		}
	}
	columnOwners := make(map[string]string, len(s.Columns))
	var schema, table, column string
	if columnNames != nil {
		schema, table, column = columnNames[0], columnNames[1], columnNames[2]
		if slices.ContainsFunc(columnNames, func(name string) bool { return len(name) > defaultIdentifierLimit }) && !s.hasLongPhysicalIdentifier() {
			schema, table, column = clipIdentifier(schema), clipIdentifier(table), clipIdentifier(column)
		}
	}
	for _, c := range s.Columns {
		columnOwners[c.ID] = c.ObjectID
		owner := owners[c.ObjectID]
		if columnNames != nil && owner.Schema == schema && owner.Name == table && c.Name == column {
			endpoint, result.Column = c.ID, c
		}
	}
	if endpoint == "" {
		if columnNames == nil {
			return References{}, fmt.Errorf("object not found: %s", selector)
		}
		return References{}, fmt.Errorf("column not found: %s", selector)
	}
	defs := map[string]string{}
	for _, d := range s.Definitions {
		defs[d.OwnerID] = d.SQL
	}
	evidence := map[string][]ReferenceEvidence{}
	for _, e := range s.Evidence {
		r := ReferenceEvidence{Evidence: e}
		if e.Snippet == "" {
			r.Definition = defs[e.OwnerID]
		}
		evidence[e.RelationshipID] = append(evidence[e.RelationshipID], r)
	}
	type step struct {
		next string
		hop  Hop
	}
	adjacent := map[string][]step{}
	for _, r := range s.Relationships {
		hop := Hop{
			Relationship: r,
			SourceName:   labels[r.Source],
			TargetName:   labels[r.Target],
			Evidence:     evidence[r.ID],
		}
		if hop.Evidence == nil {
			hop.Evidence = []ReferenceEvidence{}
			if r.Kind == "selects" {
				if owner, ok := columnOwners[r.Source]; ok {
					hop.Definition = defs[owner]
				}
			}
		}
		from, to := r.Target, r.Source
		if q.Direction == "outgoing" {
			from, to = r.Source, r.Target
		}
		adjacent[from] = append(adjacent[from], step{to, hop})
	}
	for _, a := range adjacent[endpoint] {
		result.Paths = append(result.Paths, []Hop{a.hop})
		if q.Depth == 2 && a.next != endpoint {
			for _, b := range adjacent[a.next] {
				if b.next != a.next && b.next != endpoint {
					result.Paths = append(result.Paths, []Hop{a.hop, b.hop})
				}
			}
		}
	}
	return result, nil
}

func (s *Snapshot) referenceLabels() (map[string]string, map[string]Object) {
	owners := make(map[string]Object, len(s.Objects))
	labels := make(map[string]string, len(s.Objects)+len(s.Columns))
	for _, o := range s.Objects {
		owners[o.ID] = o
	}
	for _, o := range s.Objects {
		name := referenceIdentifier(o.Name)
		if o.Kind == "function" || o.Kind == "procedure" {
			name = routineReferenceName(o.Name)
		}
		prefix := referenceIdentifier(o.Schema)
		if o.ParentID != "" && (o.Kind == "constraint" || o.Kind == "trigger" || o.Kind == "policy") {
			parent := owners[o.ParentID]
			prefix = referenceIdentifier(parent.Schema) + "." + referenceIdentifier(parent.Name)
		}
		labels[o.ID] = prefix + "." + name
	}
	for _, c := range s.Columns {
		labels[c.ID] = labels[c.ObjectID] + "." + referenceIdentifier(c.Name)
	}
	return labels, owners
}
func (r References) Print(w io.Writer) error {
	if len(r.Paths) == 0 {
		direction := r.direction
		if direction == "" {
			direction = "incoming"
		}
		_, err := fmt.Fprintf(w, "No recorded %s references.\n", direction)
		return err
	}
	first := r.Paths[0][0]
	label := first.TargetName
	if r.direction == "outgoing" {
		label = first.SourceName
	}
	if _, err := fmt.Fprintln(w, label); err != nil {
		return err
	}
	for _, p := range r.Paths {
		var labels []string
		for _, hop := range p {
			labels = append(labels, fmt.Sprintf("%s %s %s [%s]", hop.SourceName, hop.Kind, hop.TargetName, hop.Provenance))
		}
		if _, err := fmt.Fprintln(w, strings.Join(labels, "  /  ")); err != nil {
			return err
		}
		for _, hop := range p {
			if hop.Definition != "" {
				if _, err := fmt.Fprintln(w, "  "+hop.Definition); err != nil {
					return err
				}
			}
			for _, e := range hop.Evidence {
				sql := e.Snippet
				if sql == "" {
					sql = e.Definition
				}
				if _, err := fmt.Fprintln(w, "  "+sql); err != nil {
					return err
				}
			}
		}
	}
	return nil
}
