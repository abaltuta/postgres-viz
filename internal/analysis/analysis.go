package analysis

import (
	"cmp"
	"context"
	"fmt"
	"maps"
	"slices"
	"strings"
	"unicode/utf16"
	"unicode/utf8"

	"postgres-viz/internal/snapshot"
)

// libpg_query's JSON represents some singular fields unwrapped, while repeated
// fields contain tagged nodes. Keep access to that wire format in these helpers.
type node = map[string]any

func obj(v any) node { n, _ := v.(map[string]any); return n }
func child(v any, path ...string) node {
	for _, key := range path {
		v = obj(v)[key]
	}
	return obj(v)
}
func str(n node, key string) string { s, _ := n[key].(string); return s }
func items(v any) []any             { list, _ := v.([]any); return list }
func num(n node, key string) int    { v, _ := n[key].(float64); return int(v) }
func names(v any) []string {
	return collectNames(v, nil)
}
func collectNames(v any, out []string) []string {
	for _, f := range items(v) {
		if child(f, "A_Star") != nil {
			out = append(out, "*")
		} else if s := str(child(f, "String"), "sval"); s != "" {
			out = append(out, s)
		}
	}
	return out
}
func last[T any](a []T) T {
	if len(a) > 0 {
		return a[len(a)-1]
	}
	var zero T
	return zero
}
func unique(ids []string) []string {
	seen := map[string]bool{}
	var out []string
	for _, id := range ids {
		if id != "" && !seen[id] {
			seen[id] = true
			out = append(out, id)
		}
	}
	return out
}

type catalog struct {
	s                *snapshot.Snapshot
	objs             map[string]snapshot.Object
	relations        map[string][]string
	functions        map[string][]string
	signatures       map[string][]snapshot.CallParameter
	inputTypes       map[string]*string
	routineShapes    map[string]routineShape
	hiddenRoutines   map[string]bool
	cols             map[string][]snapshot.Column // read-only throughout analysis
	parents          map[string]string
	edges            map[string]bool
	catalogCalls     map[string]bool
	viewDependencies map[string]map[string]bool
	triggers         map[string][]string
}

type routineShape struct {
	returnType, variadicType string
	setReturning, aggregate  bool
}

func (r routineShape) nonScalar() bool { return r.setReturning || r.aggregate }

func index(s *snapshot.Snapshot, routines []snapshot.Routine) *catalog {
	c := &catalog{
		s: s, objs: make(map[string]snapshot.Object, len(s.Objects)+len(s.CatalogOverloads)),
		relations: map[string][]string{}, functions: map[string][]string{},
		signatures:     map[string][]snapshot.CallParameter{},
		inputTypes:     map[string]*string{},
		routineShapes:  map[string]routineShape{},
		hiddenRoutines: map[string]bool{},
		cols:           map[string][]snapshot.Column{}, parents: make(map[string]string, len(s.Columns)),
		edges: make(map[string]bool, len(s.Relationships)), catalogCalls: map[string]bool{}, triggers: map[string][]string{},
		viewDependencies: map[string]map[string]bool{},
	}
	for _, o := range s.Objects {
		c.objs[o.ID] = o
		switch o.Kind {
		case "table", "view", "matview", "foreign":
			c.relations[o.Name] = append(c.relations[o.Name], o.ID)
		}
	}
	for _, r := range routines {
		c.functions[r.Name] = append(c.functions[r.Name], r.ID)
		c.signatures[r.ID] = r.CallParameters
		c.inputTypes[r.ID] = r.InputTypes
		c.routineShapes[r.ID] = routineShape{r.ReturnType, r.VariadicType, r.SetReturning, r.Aggregate}
	}
	for _, r := range s.CatalogOverloads {
		c.objs[r.ID] = snapshot.Object{ID: r.ID, Name: r.Name, Schema: r.Schema, Kind: r.Kind}
		c.functions[r.Name] = append(c.functions[r.Name], r.ID)
		c.signatures[r.ID] = r.CallParameters
		c.inputTypes[r.ID] = r.InputTypes
		c.routineShapes[r.ID] = routineShape{r.ReturnType, r.VariadicType, r.SetReturning, r.Aggregate}
		c.hiddenRoutines[r.ID] = true
	}
	for _, col := range s.Columns {
		c.parents[col.ID] = col.ObjectID
	}
	if slices.IsSortedFunc(s.Columns, func(x, y snapshot.Column) int {
		return cmp.Or(cmp.Compare(x.ObjectID, y.ObjectID), cmp.Compare(x.Position, y.Position))
	}) {
		// Capture supplies contiguous, position-sorted columns for each object.
		start := 0
		for i, col := range s.Columns {
			end := i + 1
			if end == len(s.Columns) || col.ObjectID != s.Columns[end].ObjectID {
				c.cols[col.ObjectID] = s.Columns[start:end:end]
				start = end
			}
		}
	} else {
		for _, col := range s.Columns {
			c.cols[col.ObjectID] = append(c.cols[col.ObjectID], col)
		}
		for _, cols := range c.cols {
			slices.SortFunc(cols, func(x, y snapshot.Column) int { return cmp.Compare(x.Position, y.Position) })
		}
	}
	for _, e := range s.Relationships {
		c.edges[e.ID] = true
		if e.Kind == "calls" && e.Provenance == "catalog" {
			c.catalogCalls[e.Source] = true
		}
		if e.Kind == "selects" && e.Provenance == "catalog" {
			if c.viewDependencies[e.Source] == nil {
				c.viewDependencies[e.Source] = map[string]bool{}
			}
			c.viewDependencies[e.Source][e.Target] = true
		}
		if e.Kind == "executes" {
			if p := c.objs[e.Source].ParentID; p != "" && !slices.Contains(c.triggers[e.Target], p) {
				c.triggers[e.Target] = append(c.triggers[e.Target], p)
			}
		}
	}
	return c
}

type analyzer struct {
	*catalog
	p              *parser
	r              snapshot.Routine
	variables      plVariables
	conflict       string
	triggerRels    []string
	view           bool
	lineageOnly    bool // Propagate recursive slot origins without recording intermediate reads.
	wholeRowParent string
	wholeRowScope  *scope
	sql            string
	lastSnippet    struct {
		sql, text   string
		left, right int
	}
	columnSource      string
	columnSourcePlain bool
	columnTokens      [][2]int
	offset, delta     int
	plCallSites       map[int][]int
	body              *sqlBodyDependencies
	// A known column replaces a relation-wide reference of the same kind.
	whole, precise, uncertain map[string]bool
}

func (a *analyzer) matches(index map[string][]string, parts []string) []string {
	return a.schemaMatches(index[last(parts)], parts)
}
func (a *analyzer) schemaMatches(ids []string, parts []string) []string {
	switch len(parts) {
	case 0:
		return nil
	case 1:
		if a.r.SearchPath != nil {
			return a.pathMatches(ids, parts[0])
		}
		// Routine bodies without SET search_path inherit the caller's settings.
		if len(ids) > 0 && !a.isRoutine(ids[0]) && a.s.CatalogRelations[parts[0]] {
			return nil
		}
		if len(ids) == 1 && !a.isRoutine(ids[0]) && a.s.HiddenRelations[parts[0]] {
			return nil
		}
		return ids
	}
	schema := parts[len(parts)-2]
	var selected []string
	for _, id := range ids {
		if a.objs[id].Schema == schema {
			selected = append(selected, id)
		}
	}
	return selected
}

func (a *analyzer) isRoutine(id string) bool {
	kind := a.objs[id].Kind
	return kind == "function" || kind == "procedure"
}

func (a *analyzer) lookupPath() []string {
	path := a.r.SearchPath
	if !slices.Contains(path, "pg_catalog") {
		return append([]string{"pg_catalog"}, path...)
	}
	return path
}

func (a *analyzer) pathMatches(ids []string, name string) []string {
	if len(ids) == 0 {
		return nil
	}
	routine := a.isRoutine(ids[0])
	var matches []string
	seenTypes := map[string]bool{}
	for _, schema := range a.lookupPath() {
		if routine && schema == "pg_temp" {
			continue // PostgreSQL searches temporary schemas only for relations and types.
		}
		if schema == "$user" || (schema == "pg_catalog" && !routine && a.s.CatalogRelations[name]) {
			return nil
		}
		// A captured overload inventory includes candidates in filtered schemas.
		// Relation metadata cannot resolve shadowing in those schemas.
		if (!routine || a.s.CatalogOverloads == nil) && schema != "pg_catalog" && (schema == "pg_temp" ||
			(a.s.Schemas.Include != nil && !slices.Contains(a.s.Schemas.Include, schema)) ||
			(a.s.Schemas.Include == nil && (slices.Contains(a.s.Schemas.Exclude, schema) ||
				strings.HasPrefix(schema, "pg_") || schema == "information_schema"))) {
			return nil
		}
		for _, id := range ids {
			o := a.objs[id]
			if o.Schema != schema {
				continue
			}
			if !routine {
				return []string{id}
			}
			// Earlier schemas hide identical input signatures, not other overloads.
			if types := a.inputTypes[id]; types != nil {
				key := o.Kind + ":" + *types
				if seenTypes[key] {
					continue
				}
				seenTypes[key] = true
			}
			if !slices.Contains(matches, id) {
				matches = append(matches, id)
			}
		}
	}
	return matches
}
func (a *analyzer) rel(name, schema string) string {
	parts := []string{name}
	if schema != "" {
		parts = []string{schema, name}
	}
	ids := a.matches(a.relations, parts)
	if len(ids) == 1 {
		return ids[0]
	}
	return ""
}

func (a *analyzer) sqlRelation(rv node) string {
	if rv == nil {
		return ""
	}
	name, schema := str(rv, "relname"), str(rv, "schemaname")
	if a.body != nil {
		return a.sqlBodyRelation(name, schema)
	}
	if schema != "" {
		return a.rel(name, schema)
	}
	if (a.view || a.wholeRowParent != "") && a.s.VisibleRelations != nil {
		return a.s.VisibleRelations[name]
	}
	ids := a.matches(a.relations, []string{name})
	if len(ids) == 1 {
		return ids[0]
	}
	if len(ids) > 1 {
		a.diagnostic("ambiguous", name, name, ids)
	} else if a.r.SearchPath != nil {
		a.diagnostic("missing", name, name, nil)
	}
	return ""
}
func (a *analyzer) base(id string) binding {
	b := binding{unknownWidth: id == "", baseRow: id != ""}
	cols := a.cols[id]
	if len(cols) == 0 {
		return b
	}
	b.columns = make([]output, len(cols))
	ids := make([]string, len(cols))
	for i, c := range cols {
		ids[i] = c.ID
		// Clip capacity so appending an origin cannot overwrite its neighbor.
		b.columns[i] = output{name: c.Name, columnOrigins: columnOrigins{ids: ids[i : i+1 : i+1], typ: a.s.ColumnTypes[c.ID]}}
	}
	return b
}
func (a *analyzer) addEdge(kind, target, origin string) string {
	if target == "" || a.lineageOnly {
		return ""
	}
	if a.body != nil {
		origin = a.body.relationOrigin(target, origin)
	}
	return a.recordEdge(kind, target, origin)
}
func (a *analyzer) recordEdge(kind, target, origin string) string {
	if target == "" || origin == "" || a.lineageOnly {
		return ""
	}
	id := kind + "|" + a.r.ID + "|" + target
	if !a.edges[id] {
		a.s.Relationships = append(a.s.Relationships, snapshot.Relationship{ID: id, Kind: kind, Source: a.r.ID, Target: target, Provenance: origin})
		a.edges[id] = true
	}
	return id
}
func (a *analyzer) diagnostic(reason, identifier, snippet string, candidates []string) {
	if a.lineageOnly || a.body != nil || a.wholeRowParent != "" {
		return
	}
	a.s.Diagnostics.Unresolved = append(a.s.Diagnostics.Unresolved, snapshot.Diagnostic{
		OwnerID: a.r.ID, Identifier: identifier, Reason: reason,
		Snippet: snippet, CandidateIDs: unique(candidates),
	})
}
func (a *analyzer) recordCall(parts, ids []string, origin string) string {
	if slices.ContainsFunc(ids, func(id string) bool { return a.hiddenRoutines[id] }) {
		return ""
	}
	if len(ids) > 1 {
		label := strings.Join(parts, ".")
		a.diagnostic("ambiguous", label, label+"(...)", ids)
		return ""
	}
	if len(ids) == 1 && (ids[0] != a.r.ID || origin == "parsed") {
		return a.addEdge("calls", ids[0], origin)
	}
	return ""
}
func (a *analyzer) table(kind, id string) {
	if id != "" && !a.view && !a.lineageOnly {
		a.whole[kind+"|"+id] = true
	}
}
func (a *analyzer) finish() {
	for _, key := range slices.Sorted(maps.Keys(a.whole)) {
		kind, id, _ := strings.Cut(key, "|")
		if a.uncertain[key] {
			a.addEdge(kind, id, "fallback")
		} else if !a.precise[key] || (a.body != nil && kind == "reads" && a.body.wholeRows[id]) {
			a.addEdge(kind, id, "parsed")
		}
	}
}

const quotedIdent = `"(?:[^"]|"")*"`
const ident = `(?:` + quotedIdent + `|[\pL_][\pL\pN_$]*)`

func units(s string) int {
	n := 0
	for _, r := range s {
		n += utf16.RuneLen(r)
	}
	return n
}
func (a *analyzer) snippetAt(location int) string {
	s := a.sql
	if location < 0 || location > len(s) {
		return ""
	}
	last := &a.lastSnippet
	// callStatementSource can replace a.sql directly.
	if last.sql == s && location >= last.left && location <= last.right {
		return last.text
	}
	left := strings.LastIndexByte(s[:location], '\n') + 1
	right := strings.IndexByte(s[location:], '\n')
	if right < 0 {
		right = len(s) - location
	}
	right += location
	last.sql, last.left, last.right = s, left, right
	last.text = clip(strings.Join(strings.Fields(s[left:right]), " "), 240)
	return last.text
}
func clip(s string, n int) string {
	r := []rune(s)
	if len(r) > n {
		return string(r[:n])
	}
	return s
}
func (a *analyzer) column(kind, id string, loc int, parts ...string) {
	a.columnEdge(kind, id, loc, columnProof{}, parts...)
}

type columnProof struct {
	whole     bool
	parameter bool
}

func (a *analyzer) columnEdge(kind, id string, loc int, proof columnProof, parts ...string) {
	parent := a.parents[id]
	if parent == "" || a.wholeRowParent != "" || a.lineageOnly {
		return
	}
	if a.view {
		kind = "selects"
	}
	origin := "parsed"
	if a.body != nil {
		if kind == "reads" {
			origin = a.body.columnReadOrigin(id, parent, proof)
		} else {
			origin = a.body.relationOrigin(id, origin)
		}
	}
	edge := a.recordEdge(kind, id, origin)
	if edge == "" {
		return
	}
	a.precise[kind+"|"+parent] = true
	if a.body != nil && kind == "reads" && origin == "catalog" {
		return // Preserve the catalog evidence for SQL-standard reads.
	}
	a.columnEvidence(edge, loc, parts)
}

func (a *analyzer) columnEvidence(edge string, loc int, parts []string) {
	pos := loc + a.delta
	left, right := pos, pos
	if len(parts) != 0 && a.offset >= 0 && loc >= 0 && pos >= 0 && pos < len(a.sql) {
		left, right = a.identifierSpan(pos, parts, false)
	}
	a.evidence(edge, loc, strings.Join(parts, "."), left, right)
}

func (a *analyzer) evidence(edge string, loc int, identifier string, left, right int) {
	if loc < 0 {
		return
	}
	pos := loc + a.delta
	snippet := a.snippetAt(pos)
	if snippet == "" {
		snippet = identifier
	}
	e := snapshot.Evidence{ID: fmt.Sprintf("e%d", len(a.s.Evidence)), OwnerID: a.r.ID, RelationshipID: edge, Provenance: "parsed", Snippet: snippet}
	if a.offset >= 0 && right > left && utf8.ValidString(a.sql[:left]) {
		start := units(a.r.Definition[:a.offset]) + units(a.sql[:left])
		end := start + units(a.sql[left:right])
		e.Start, e.End = &start, &end
	}
	a.s.Evidence = append(a.s.Evidence, e)
}
func (a *analyzer) source(sql string, delta int, exact bool) {
	a.columnSource, a.columnSourcePlain, a.columnTokens = "", false, nil
	a.sql, a.delta, a.offset = sql, delta, -1
	if exact {
		i := strings.Index(a.r.Definition, sql)
		if i >= 0 && i == strings.LastIndex(a.r.Definition, sql) {
			a.offset = i
		}
	}
}

func Analyze(ctx context.Context, s *snapshot.Snapshot, routines []snapshot.Routine) error {
	c := index(s, routines)
	bodyEdges := sqlBodyEdges(s.Relationships)
	classified := map[string]bool{}
	p := &parser{ctx: ctx}
	defer p.close()
	fallbacks := 0
	owners := slices.Clone(routines)
	for _, d := range s.Definitions {
		o := c.objs[d.OwnerID]
		if o.Kind == "trigger" {
			c.triggerPredicate(p, o, d)
		}
		if o.Kind == "policy" {
			c.policyPredicate(p, o, d)
		}
		if o.Kind == "index" {
			c.indexExpression(p, o, d.SQL)
		}
		if o.Kind == "view" || o.Kind == "matview" {
			owners = append(owners, snapshot.Routine{ID: o.ID, Schema: o.Schema, Name: o.Name, Language: "sql", Body: d.SQL, Definition: d.SQL})
		}
	}
	for _, o := range s.Objects {
		if sql := s.ConstraintIndexSQL[o.ID]; sql != "" {
			c.indexExpression(p, o, sql)
		}
	}
	for _, r := range owners {
		p.version = r.ServerVersion
		if err := ctx.Err(); err != nil {
			return err
		}
		if r.Language != "sql" && r.Language != "plpgsql" {
			continue
		}
		if r.Definition == "" {
			r.Definition = r.Body
		}
		a := &analyzer{
			catalog: c, p: p, r: r, variables: plVariables{},
			triggerRels: c.triggers[r.ID], view: c.objs[r.ID].Kind == "view" || c.objs[r.ID].Kind == "matview",
			whole: map[string]bool{}, precise: map[string]bool{}, uncertain: map[string]bool{},
		}
		if r.HasSQLBody {
			a.analyzeSQLBody(bodyEdges[r.ID], classified)
			if ctx.Err() != nil {
				return ctx.Err()
			}
			continue
		}
		if err := a.analyze(); err != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			if !a.view {
				a.fallback()
				fallbacks++
			}
		}
		a.finish()
	}
	if len(classified) != 0 {
		s.Relationships = slices.DeleteFunc(s.Relationships, func(e snapshot.Relationship) bool { return classified[e.ID] })
	}
	if fallbacks > 0 {
		s.Diagnostics.Warnings = append(s.Diagnostics.Warnings, fmt.Sprintf("%d routines required fallback analysis", fallbacks))
	}
	if n := len(s.Diagnostics.Unresolved); n > 0 {
		s.Diagnostics.Warnings = append(s.Diagnostics.Warnings, fmt.Sprintf("%d unresolved SQL references", n))
	}
	return ctx.Err()
}
