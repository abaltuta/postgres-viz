package analysis

import (
	"maps"
	"slices"
	"strconv"
	"strings"

	"postgres-viz/internal/snapshot"
)

type columnOrigins struct {
	ids   []string
	whole []string // Fields contributed by a resolved whole-row value.
	typ   string   // Catalog type of a single, resolved value.
}

func (o *columnOrigins) append(other columnOrigins) {
	o.ids = append(o.ids, other.ids...)
	o.whole = append(o.whole, other.whole...)
	o.typ = ""
}

func (o columnOrigins) unique() columnOrigins {
	return columnOrigins{ids: unique(o.ids), whole: unique(o.whole), typ: o.typ}
}

func (o columnOrigins) merged(other columnOrigins) columnOrigins {
	return columnOrigins{ids: unique(slices.Concat(o.ids, other.ids)), whole: unique(slices.Concat(o.whole, other.whole))}
}

type output struct {
	columnOrigins
	name         string
	omitFromStar bool
	expr         node
	slot         *output // Range-instance column identity, preserved through unaliased joins.
}
type binding struct {
	columns      []output
	unknownWidth bool
	baseRow      bool
}

func (b *binding) append(other binding) {
	b.columns = append(b.columns, other.columns...)
	b.unknownWidth = b.unknownWidth || other.unknownWidth
}

// VALUES rows and set operations combine corresponding output columns.
func (b *binding) mergeRow(other binding, includeOrigins bool) {
	b.unknownWidth = b.unknownWidth || other.unknownWidth || len(b.columns) != len(other.columns)
	for i := range min(len(b.columns), len(other.columns)) {
		col, operand := &b.columns[i], other.columns[i]
		typ := col.typ
		if b.unknownWidth || typ != operand.typ {
			typ = ""
		}
		col.expr = nil
		if includeOrigins {
			col.columnOrigins = col.merged(operand.columnOrigins)
		}
		col.typ = typ
	}
}

func (b binding) lookup(name string) ([]string, int) {
	origins, hits := b.lookupOrigins(name)
	return origins.ids, hits
}
func (b binding) lookupOrigins(name string) (columnOrigins, int) {
	var origins columnOrigins
	var typ string
	hits := 0
	for _, c := range b.columns {
		if c.name == name {
			hits++
			origins.append(c.columnOrigins)
			typ = c.typ
		}
	}
	if hits == 1 && !b.unknownWidth {
		origins.typ = typ
	}
	return origins.unique(), hits
}
func (b binding) refs() columnOrigins {
	var origins columnOrigins
	for _, c := range b.columns {
		origins.append(c.columnOrigins)
	}
	return origins.unique()
}
func (b binding) scalarRefs() columnOrigins {
	origins := b.refs()
	if !b.unknownWidth && len(b.columns) == 1 {
		origins.typ = b.columns[0].typ
	}
	return origins
}
func (b binding) wholeRowRefs() columnOrigins {
	origins := b.refs()
	if b.baseRow {
		origins.whole = origins.ids
	}
	return origins
}
func (b binding) star() binding {
	if slices.ContainsFunc(b.columns, func(c output) bool { return c.omitFromStar }) {
		b.columns = slices.DeleteFunc(slices.Clone(b.columns), func(c output) bool { return c.omitFromStar })
	}
	return b
}
func (b binding) renamed(aliases []string) binding {
	if len(aliases) == 0 {
		return b
	}
	b.columns = slices.Clone(b.columns)
	for i, name := range aliases {
		if i >= len(b.columns) {
			break
		}
		b.columns[i].name = name
	}
	return b
}

type scope struct {
	parent  *scope
	names   []rangeName
	ctes    map[string]*cteBinding
	sources []binding
	windows map[string]columnOrigins
}

// Recursive WITH exposes sibling names before their queries have been visited.
type cteBinding struct {
	columns   binding
	generated []output
	resolve   func() binding
}

func (c *cteBinding) get() binding {
	if resolve := c.resolve; resolve != nil {
		c.resolve = nil // Self-references see the current anchor binding.
		c.columns = resolve()
	}
	return c.columns
}

type rangeName struct {
	name, schema string
	columns      binding
}

func newScope(parent *scope) *scope {
	return &scope{parent: parent, ctes: map[string]*cteBinding{}}
}
func (s *scope) cte(name string) (*cteBinding, bool) {
	for cur := s; cur != nil; cur = cur.parent {
		if b, ok := cur.ctes[name]; ok {
			return b, cur != s
		}
	}
	return nil, false
}
func (s *scope) qualified(schema, name string) []binding {
	for ; s != nil; s = s.parent {
		var matches []binding
		for _, source := range s.names {
			if source.name == name && (schema == "" || schema == source.schema) {
				matches = append(matches, source.columns)
			}
		}
		if len(matches) > 0 {
			return matches
		}
	}
	return nil
}
func (s *scope) local(name string) (columnOrigins, int) {
	var origins columnOrigins
	var typ string
	total := 0
	unknown := false
	for _, b := range s.sources {
		c, n := b.lookupOrigins(name)
		total += n
		origins.append(c)
		if n > 0 {
			typ = c.typ
		}
		unknown = unknown || b.unknownWidth
	}
	if total == 1 && !unknown {
		origins.typ = typ
	}
	return origins.unique(), total
}
func (s *scope) unqualified(name string) (columnOrigins, int) {
	for ; s != nil; s = s.parent {
		ids, total := s.local(name)
		if total > 0 {
			return ids, total
		}
		// An unnamed field of an opaque row can hide a correlated column.
		// Stop here with an unknown origin, as for a local function output.
		if slices.ContainsFunc(s.sources, func(b binding) bool { return b.unknownWidth }) {
			return columnOrigins{}, 1
		}
	}
	return columnOrigins{}, 0
}
func (s *scope) star() binding {
	var b binding
	for _, source := range s.sources {
		b.append(source.star())
	}
	return b
}

func expandsStar(fields any) bool {
	return child(last(items(fields)), "A_Star") != nil
}

func (a *analyzer) columnRef(n node, s *scope, consumeRow bool) (binding, columnOrigins) {
	parts := names(n["fields"])
	if len(parts) == 0 {
		return binding{unknownWidth: true}, columnOrigins{}
	}
	name, loc := last(parts), num(n, "location")
	star := expandsStar(n["fields"])
	starOperand := n["starOperand"] == true
	qualifiedLength := len(parts)
	if starOperand {
		qualifiedLength--
	}
	var source binding
	var origins columnOrigins
	var candidates []string
	var hits int
	var variableBinding bool
	if len(parts) == 1 {
		if star {
			source = s.star()
			hits = 1
		} else {
			origins, hits = s.unqualified(name)
			// PostgreSQL tries columns in all visible scopes before a whole-row name.
			if hits == 0 {
				matches := s.qualified("", name)
				hits = len(matches)
				for _, row := range matches {
					origins.append(row.wholeRowRefs())
				}
			}
		}
	} else {
		qual := parts[qualifiedLength-2]
		var schema string
		if qualifiedLength >= 3 {
			schema = parts[qualifiedLength-3]
		}
		boundVariable := n["boundVariable"] == true
		matches := s.qualified(schema, qual)
		multipleShapes := false
		if rows, exists := a.variables[variableName{schema, qual}]; exists && qualifiedLength <= 3 {
			var records []binding
			for _, row := range rows {
				records = append(records, a.base(row))
			}
			if len(rows) == 0 && (len(matches) == 0 || a.conflict == "use_variable") {
				return binding{unknownWidth: true}, columnOrigins{}
			}
			if len(records) > 0 {
				hasField := func(b binding) bool {
					if star || starOperand {
						return true
					}
					_, n := b.lookup(name)
					return n > 0
				}
				// PL/pgSQL considers a qualified column and a record field
				// independently. A range name alone doesn't resolve the column.
				useRecord := boundVariable || a.conflict == "use_variable" || len(matches) == 0 ||
					(a.conflict != "" && !slices.ContainsFunc(matches, hasField))
				if a.conflict == "error" && !slices.ContainsFunc(records, hasField) {
					// Looking up an absent field of a known PL record raises
					// undefined_column before the ambiguity check.
					useRecord = true
				}
				switch {
				case useRecord:
					matches = records
					multipleShapes = len(records) > 1
					variableBinding = true
				case a.conflict == "error":
					matches = append(matches, records...)
				}
			}
		}
		for _, b := range matches {
			if star {
				fields := b.star()
				source.append(fields)
				if consumeRow {
					origins.append(fields.wholeRowRefs())
				}
				hits++
				continue
			}
			refs, n := b.lookupOrigins(name)
			origins.append(refs)
			hits += n
			if len(matches) == 1 {
				origins.typ = refs.typ
			}
			if n == 0 && !multipleShapes {
				for _, id := range b.refs().ids {
					candidates = append(candidates, a.parents[id])
				}
			}
		}
		if multipleShapes && hits > 0 {
			source.unknownWidth = source.unknownWidth || hits > 1
			hits = 1
		} else if !multipleShapes && len(matches) > 1 {
			hits = len(matches)
		}
	}
	if star {
		if !consumeRow || len(parts) == 1 {
			origins = source.refs()
		}
	} else if len(parts) <= 2 {
		whole := variableName{name: name}
		if len(parts) == 2 {
			whole.label = parts[0]
		}
		if rows, ok := a.variables[whole]; ok {
			if hits == 0 || a.conflict == "use_variable" || n["boundVariable"] == true {
				variableBinding = true
				origins, hits = columnOrigins{}, 1
				for _, row := range rows {
					origins.append(a.base(row).wholeRowRefs())
				}
				origins.typ = a.parameterTypes[whole]
			} else if a.conflict == "error" {
				hits++
			}
		}
	}
	origins = origins.unique()
	parameter := variableBinding && a.body != nil && a.r.ArgRelations != nil
	if !a.readReference(parts, loc, origins, hits, candidates, parameter) {
		return binding{unknownWidth: true}, columnOrigins{}
	}
	// The catalog deparser uses a qualified star for whole-row variables.
	// Catalog capture already accounts for ordinary field reads.
	if a.wholeRowParent != "" && star && len(parts) >= 2 && (a.wholeRowScope == nil || a.wholeRowScope == s) {
		for _, id := range origins.ids {
			if a.parents[id] == a.wholeRowParent {
				a.addEdge("reads", id, "parsed")
			}
		}
	}
	return source, origins
}

// PostgreSQL parses (alias).field and $1.field as indirection. Resolve a
// single field through the operand's binding so sibling columns stay unread.
func (a *analyzer) directColumn(v any, s *scope) node {
	if cr := child(v, "ColumnRef"); cr != nil {
		return cr
	}
	if p := child(v, "ParamRef"); p != nil {
		name := "$" + strconv.Itoa(num(p, "number"))
		key := variableName{name: name}
		if len(a.variables[key]) > 0 || a.parameterTypes[key] != "" {
			return node{"fields": []any{node{"String": node{"sval": name}}}, "location": p["location"], "boundVariable": true}
		}
		return nil
	}
	ind := child(v, "A_Indirection")
	fields := items(ind["indirection"])
	if len(fields) != 1 || len(names(fields)) == 0 {
		return nil
	}
	if p := child(ind, "arg", "ParamRef"); p != nil {
		name := "$" + strconv.Itoa(num(p, "number"))
		if len(a.variables[variableName{name: name}]) == 0 {
			return nil
		}
		return node{
			"fields":        []any{node{"String": node{"sval": name}}, fields[0]},
			"location":      p["location"],
			"boundVariable": true,
		}
	}
	cr := child(ind, "arg", "ColumnRef")
	parts := names(cr["fields"])
	if expandsStar(cr["fields"]) && len(parts) >= 2 && len(parts) <= 3 {
		return node{"fields": slices.Concat(items(cr["fields"]), fields), "location": cr["location"], "starOperand": true}
	}
	if len(parts) == 2 {
		rows := a.variables[variableName{label: parts[0], name: parts[1]}]
		if len(rows) == 0 {
			return nil
		}
		if a.conflict != "use_variable" {
			for _, b := range s.qualified("", parts[0]) {
				if _, hits := b.lookup(parts[1]); hits > 0 {
					return nil
				}
			}
		}
		return node{"fields": slices.Concat(items(cr["fields"]), fields), "location": cr["location"], "boundVariable": true}
	}
	if len(parts) != 1 {
		return nil
	}
	name := parts[0]
	_, columns := s.unqualified(name)
	ranges := len(s.qualified("", name))
	rows, variable := a.variables[variableName{name: name}]
	useVariable := variable && (a.conflict == "use_variable" || (columns == 0 && ranges == 0))
	if useVariable && len(rows) == 0 {
		return nil
	}
	if !useVariable && (columns > 0 || ranges == 0 || (variable && a.conflict == "error")) {
		return nil
	}
	return node{"fields": []any{items(cr["fields"])[0], fields[0]}, "location": cr["location"], "boundVariable": useVariable}
}

func (a *analyzer) readReference(parts []string, loc int, origins columnOrigins, hits int, candidates []string, parameter bool) bool {
	if a.lineageOnly {
		return hits == 1
	}
	if hits != 1 {
		label := strings.Join(parts, ".")
		reason := "missing"
		if hits > 1 {
			reason = "ambiguous"
			candidates = origins.ids
		}
		snippet := snippetAt(a.sql, loc+a.delta)
		if snippet == "" {
			snippet = label
		}
		a.diagnostic(reason, label, snippet, candidates)
		if !a.view {
			for _, id := range candidates {
				if p := a.parents[id]; p != "" {
					id = p
				}
				a.table("reads", id)
				a.uncertain["reads|"+id] = true
			}
		}
		return false
	}
	for _, id := range origins.ids {
		a.columnEdge("reads", id, loc, columnProof{whole: slices.Contains(origins.whole, id), parameter: parameter}, parts...)
	}
	return true
}

func (a *analyzer) expr(v any, s *scope) columnOrigins {
	switch n := v.(type) {
	case []any:
		var origins columnOrigins
		for _, item := range n {
			origins.append(a.expr(item, s))
		}
		return origins.unique()
	case map[string]any:
		// PostgreSQL repeats the source expression on each assignment target.
		if num(child(n, "MultiAssignRef"), "colno") > 1 {
			return columnOrigins{}
		}
		if c := a.directColumn(n, s); c != nil {
			_, origins := a.columnRef(c, s, true)
			return origins
		}
		if ind := child(n, "A_Indirection"); ind != nil {
			return a.indirectField(ind, s)
		}
		if link := child(n, "SubLink"); str(link, "subLinkType") == "EXISTS_SUBLINK" {
			q := child(link, "subselect", "SelectStmt")
			out := a.selectStmt(q, s)
			if simpleExistsTargets(q) {
				return columnOrigins{}
			}
			return out.refs()
		}
		if link := child(n, "SubLink"); str(link, "subLinkType") == "EXPR_SUBLINK" {
			return a.selectStmt(child(link, "subselect", "SelectStmt"), s).scalarRefs()
		}
		if q := child(n, "SelectStmt"); q != nil {
			return a.selectStmt(q, s).refs()
		}
		var origins columnOrigins
		if row := child(n, "RowExpr"); row != nil {
			// A row constructor expands qualified stars into separate fields.
			for _, arg := range items(row["args"]) {
				if cr := child(arg, "ColumnRef"); expandsStar(cr["fields"]) {
					_, fields := a.columnRef(cr, s, false)
					origins.append(fields)
				} else {
					origins.append(a.expr(arg, s))
				}
			}
			return origins.unique()
		}
		if f := child(n, "FuncCall"); f != nil {
			a.parsedCall(f, "function")
			if over := child(f, "over"); over != nil {
				name := str(over, "name")
				if name == "" {
					name = str(over, "refname")
				}
				origins.append(s.windows[name])
			}
		}
		for _, key := range slices.Sorted(maps.Keys(n)) {
			origins.append(a.expr(n[key], s))
		}
		return origins.unique()
	}
	return columnOrigins{}
}

// Plain projected columns do not determine the row count of a simple SELECT.
// Still analyze the query so references at their actual source sites survive.
func simpleExistsTargets(q node) bool {
	if str(q, "op") != "SETOP_NONE" || q["distinctClause"] != nil || q["groupClause"] != nil ||
		q["havingClause"] != nil || q["valuesLists"] != nil {
		return false
	}
	for _, target := range items(q["targetList"]) {
		value := child(target, "ResTarget", "val")
		if child(value, "ColumnRef") == nil && child(value, "A_Const") == nil {
			return false
		}
	}
	return true
}

func (a *analyzer) jsonTableOutputs(columns any, common columnOrigins, s *scope) binding {
	var b binding
	for _, item := range items(columns) {
		c := child(item, "JsonTableColumn")
		switch str(c, "coltype") {
		case "JTC_NESTED":
			refs := common.merged(a.expr(c["pathspec"], s))
			b.append(a.jsonTableOutputs(c["columns"], refs, s))
		case "JTC_FOR_ORDINALITY":
			b.columns = append(b.columns, output{name: str(c, "name")})
		default:
			refs := common.merged(a.expr(c, s))
			b.columns = append(b.columns, output{name: str(c, "name"), columnOrigins: refs})
		}
	}
	return b
}

func (a *analyzer) functionOutputs(r node, s *scope) (binding, string) {
	alias := child(r, "alias")
	aliases := names(alias["colnames"])
	functions := items(r["functions"])
	var b binding
	appendColumn := func(col output) {
		if b.unknownWidth && len(b.columns) < len(aliases) {
			// The preceding function can shift this output under a different alias.
			col = output{}
		}
		b.columns = append(b.columns, col)
	}
	var defaultName string
	for i, item := range functions {
		pair := items(child(item, "List")["items"])
		expr, definition := pair[0], pair[1]
		refs := a.expr(item, s)
		name := expressionName(expr)
		if i == 0 {
			defaultName = name
		}
		defs := items(child(definition, "List")["items"])
		if len(functions) == 1 && len(defs) == 0 {
			defs = items(r["coldeflist"])
		}
		if len(defs) > 0 {
			for _, def := range defs {
				appendColumn(output{name: str(child(def, "ColumnDef"), "colname")})
			}
			continue
		}
		call := child(expr, "FuncCall")
		series := a.view && a.builtinSeries(call)
		knownWidth := series || a.scalarRangeFunction(call)
		if a.view && a.s.SeriesOverloadViews != nil && last(names(call["funcname"])) == "generate_series" {
			knownWidth = series
		}
		if !knownWidth {
			b.unknownWidth = true
			continue
		}
		if aliasName := str(alias, "aliasname"); len(functions) == 1 && aliasName != "" {
			name = aliasName
		}
		col := output{name: name}
		if series {
			col.columnOrigins = refs
		}
		appendColumn(col)
	}
	// The known outputs give a lower bound on the ordinal's position. Keep
	// the default name only when the aliases cannot reach that position.
	if r["ordinality"] == true && (!b.unknownWidth || len(aliases) <= len(b.columns)) {
		b.columns = append(b.columns, output{name: "ordinality"})
	}
	// Renaming this prefix can discard names at uncertain positions, while
	// leaving names past the end of the alias list intact.
	for len(b.columns) < len(aliases) {
		b.columns = append(b.columns, output{})
	}
	return b, defaultName
}

func (a *analyzer) builtinSeries(call node) bool {
	parts := names(call["funcname"])
	args := items(call["args"])
	if last(parts) != "generate_series" || len(args) < 2 || len(args) > 4 {
		return false
	}
	qualified := slices.Equal(parts, []string{"pg_catalog", "generate_series"})
	if !qualified && (len(parts) != 1 || a.s.SeriesOverloadViews == nil) {
		return false
	}
	argNames := callArgumentNames(args)
	return !slices.ContainsFunc(a.s.SeriesOverloadViews[a.r.ID], func(candidate snapshot.SeriesOverload) bool {
		return (!qualified || candidate.Schema == "pg_catalog") && acceptsCall(candidate.Parameters, argNames, call["func_variadic"] == true)
	})
}

func (a *analyzer) scalarRangeFunction(call node) bool {
	parts := names(call["funcname"])
	name := last(parts)
	switch name {
	case "generate_series":
	case "unnest":
		// A literal array of constants has a scalar element type. Composite
		// arrays and multi-argument unnest may contribute several columns.
		args := items(call["args"])
		if len(args) != 1 {
			return false
		}
		elements := items(child(args[0], "A_ArrayExpr")["elements"])
		if len(elements) == 0 || slices.ContainsFunc(elements, func(e any) bool { return child(e, "A_Const") == nil }) {
			return false
		}
	default:
		return false
	}
	if len(parts) > 1 {
		return parts[len(parts)-2] == "pg_catalog"
	}
	return !slices.ContainsFunc(a.functions[name], func(id string) bool {
		return a.objs[id].Schema != "pg_catalog"
	})
}

func (a *analyzer) from(item node, s *scope) binding {
	var b binding
	var generated []output
	var outerCTE bool
	var alias node
	var defaultName, schema string
	switch {
	case child(item, "RangeTableSample") != nil:
		sample := child(item, "RangeTableSample")
		a.expr(sample["args"], s)
		a.expr(sample["repeatable"], s)
		return a.from(child(sample, "relation"), s)
	case child(item, "RangeVar") != nil:
		r := child(item, "RangeVar")
		alias = child(r, "alias")
		defaultName = str(r, "relname")
		schema = str(r, "schemaname")
		var cte *cteBinding
		if schema == "" {
			cte, outerCTE = s.cte(defaultName)
		}
		transition, transitionAlias := a.r.TransitionRelations[defaultName]
		if cte != nil {
			b = cte.get()
			generated = cte.generated
		} else if schema == "" && transitionAlias {
			a.table("reads", transition)
			b = a.base(transition)
		} else {
			id := a.sqlRelation(r)
			a.table("reads", id)
			b = a.base(id)
			schema = a.objs[id].Schema
		}
	case child(item, "RangeSubselect") != nil:
		r := child(item, "RangeSubselect")
		alias = child(r, "alias")
		parent := s
		if r["lateral"] != true {
			// Same-level CTEs are visible, but earlier FROM items are not.
			parent = &scope{parent: s.parent, ctes: s.ctes}
		}
		b = a.statement(child(r, "subquery"), parent)
	case child(item, "RangeFunction") != nil:
		r := child(item, "RangeFunction")
		alias = child(r, "alias")
		b, defaultName = a.functionOutputs(r, s)
	case child(item, "JsonTable") != nil:
		r := child(item, "JsonTable")
		alias = child(r, "alias")
		defaultName = "json_table"
		common := a.expr([]any{r["context_item"], r["pathspec"], r["passing"], r["on_error"]}, s)
		b = a.jsonTableOutputs(r["columns"], common, s)
	case child(item, "RangeTableFunc") != nil:
		r := child(item, "RangeTableFunc")
		alias = child(r, "alias")
		defaultName = "xmltable"
		common := a.expr([]any{r["docexpr"], r["rowexpr"], r["namespaces"]}, s)
		for _, item := range items(r["columns"]) {
			c := child(item, "RangeTableFuncCol")
			col := output{name: str(c, "colname")}
			if c["for_ordinality"] != true {
				col.columnOrigins = common.merged(a.expr(c, s))
			}
			b.columns = append(b.columns, col)
		}
	case child(item, "JoinExpr") != nil:
		j := child(item, "JoinExpr")
		alias = child(j, "alias")
		// The operands share the current query level for lateral references.
		locals := *s
		locals.names = slices.Clip(s.names)
		locals.sources = slices.Clip(s.sources)
		l := a.from(child(j, "larg"), &locals)
		locals.sources = append(locals.sources, l)
		r := a.from(child(j, "rarg"), &locals)
		// ON sees only the joined operands and enclosing queries.
		locals.names = locals.names[len(s.names):]
		locals.sources = []binding{l, r}
		a.expr(j["quals"], &locals)
		keys := names(j["usingClause"])
		if j["isNatural"] == true {
			for _, col := range l.columns {
				if _, hits := r.lookup(col.name); hits > 0 {
					keys = append(keys, col.name)
				}
			}
		}
		var merged binding
		for _, name := range unique(keys) {
			left, _ := l.lookupOrigins(name)
			right, _ := r.lookupOrigins(name)
			origins := left.merged(right)
			for _, id := range origins.ids {
				a.columnEdge("reads", id, -1, columnProof{whole: slices.Contains(origins.whole, id)}, name)
			}
			switch str(j, "jointype") {
			case "JOIN_LEFT":
				origins = left
			case "JOIN_RIGHT":
				origins = right
			}
			merged.columns = append(merged.columns, output{name: name, columnOrigins: origins})
		}
		for i := range merged.columns {
			merged.columns[i].slot = &merged.columns[i]
		}
		b.columns = slices.Clone(merged.columns)
		b.unknownWidth = l.unknownWidth || r.unknownWidth
		for _, side := range []binding{l, r} {
			for _, col := range side.columns {
				if j["isNatural"] == true && col.name == "" {
					// An inferred output name can affect NATURAL JOIN's merged columns.
					b.unknownWidth = true
				}
				if !slices.Contains(keys, col.name) {
					b.columns = append(b.columns, col)
				}
			}
		}
		if alias == nil {
			s.names = append(s.names, locals.names...)
			if usingAlias := str(child(j, "join_using_alias"), "aliasname"); usingAlias != "" {
				s.names = append(s.names, rangeName{name: usingAlias, columns: merged})
			}
		}
	default:
		a.expr(item, s)
		b.unknownWidth = true
	}
	b = b.renamed(names(alias["colnames"]))
	if len(generated) > 0 {
		// PostgreSQL adds SEARCH and CYCLE columns after applying range aliases.
		b.columns = slices.Clip(b.columns)
		for _, col := range generated {
			col.omitFromStar = outerCTE
			b.columns = append(b.columns, col)
		}
	}
	name := str(alias, "aliasname")
	if name == "" {
		name = defaultName
	} else {
		schema = ""
	}
	if name != "" {
		// Each use of a CTE (and each alias of a join) is a fresh range.
		b.columns = slices.Clone(b.columns)
		for i := range b.columns {
			b.columns[i].slot = &b.columns[i]
		}
		s.names = append(s.names, rangeName{name, schema, b})
	}
	return b
}

func (a *analyzer) outputs(targets any, s *scope) binding {
	var out binding
	for _, target := range items(targets) {
		t := child(target, "ResTarget")
		value := t["val"]
		start := len(out.columns)
		out.append(a.project(value, str(t, "name"), s))
		if expandsStar(child(value, "ColumnRef")["fields"]) || expandsStar(child(value, "A_Indirection")["indirection"]) {
			// Expanded columns can originate from different SELECT scopes.
			for i := start; i < len(out.columns); i++ {
				out.columns[i].expr = nil
			}
		} else if len(out.columns) == start+1 {
			out.columns[start].expr = obj(value)
		}
	}
	return out
}

func (a *analyzer) project(value any, name string, s *scope) binding {
	if cr := a.directColumn(value, s); cr != nil {
		b, origins := a.columnRef(cr, s, false)
		if expandsStar(cr["fields"]) {
			return b
		}
		if name == "" {
			name = last(names(cr["fields"]))
		}
		return binding{columns: []output{{name: name, columnOrigins: origins}}}
	}
	operand := value
	for collate := child(operand, "CollateClause"); collate != nil; collate = child(operand, "CollateClause") {
		operand = collate["arg"]
	}
	if link := child(operand, "SubLink"); str(link, "subLinkType") == "EXPR_SUBLINK" {
		b := a.selectStmt(child(link, "subselect", "SelectStmt"), s)
		if name == "" && !b.unknownWidth && len(b.columns) == 1 {
			name = b.columns[0].name
		}
		return binding{columns: []output{{name: name, columnOrigins: b.scalarRefs()}}}
	}
	if name == "" {
		name = expressionName(value)
	}
	// A composite expression ending in .* expands according to its result type.
	return binding{
		columns:      []output{{name: name, columnOrigins: a.expr(value, s)}},
		unknownWidth: expandsStar(child(value, "A_Indirection")["indirection"]),
	}
}

func expressionName(value any) string {
	var fallbackName string
	for {
		if collate := child(value, "CollateClause"); collate != nil {
			value = collate["arg"]
			continue
		}
		if cast := child(value, "TypeCast"); cast != nil {
			if fallbackName == "" {
				fallbackName = last(names(child(cast, "typeName")["names"]))
			}
			value = cast["arg"]
			continue
		}
		if c := child(value, "CaseExpr"); c != nil {
			// CASE and casts supply weak labels. A strong ELSE label wins
			// over either, otherwise the outermost weak label wins.
			if fallbackName == "" {
				fallbackName = "case"
			}
			value = c["defresult"]
			if value == nil {
				return fallbackName
			}
			continue
		}
		if ind := child(value, "A_Indirection"); ind != nil {
			// Subscripts leave the last field or operand name intact.
			fields := items(ind["indirection"])
			if expandsStar(fields) {
				fields = fields[:len(fields)-1]
			}
			if name := last(names(fields)); name != "" {
				return name
			}
			value = ind["arg"]
			continue
		}
		break
	}
	if cr := child(value, "ColumnRef"); cr != nil {
		fields := items(cr["fields"])
		if expandsStar(fields) {
			fields = fields[:len(fields)-1]
		}
		return last(names(fields))
	}
	if f := child(value, "FuncCall"); f != nil {
		return last(names(f["funcname"]))
	}
	if child(value, "JsonObjectConstructor") != nil {
		return "json_object"
	}
	if child(value, "JsonArrayConstructor") != nil || child(value, "JsonArrayQueryConstructor") != nil {
		return "json_array"
	}
	if child(value, "JsonArrayAgg") != nil {
		return "json_arrayagg"
	}
	if child(value, "JsonSerializeExpr") != nil {
		return "json_serialize"
	}
	if child(value, "JsonObjectAgg") != nil {
		return "json_objectagg"
	}
	switch str(child(value, "JsonFuncExpr"), "op") {
	case "JSON_EXISTS_OP":
		return "json_exists"
	case "JSON_QUERY_OP":
		return "json_query"
	case "JSON_VALUE_OP":
		return "json_value"
	}
	if child(value, "A_ArrayExpr") != nil {
		return "array"
	}
	if child(value, "RowExpr") != nil {
		return "row"
	}
	if child(value, "CoalesceExpr") != nil {
		return "coalesce"
	}
	if child(value, "GroupingFunc") != nil {
		return "grouping"
	}
	switch str(child(value, "SubLink"), "subLinkType") {
	case "EXISTS_SUBLINK":
		return "exists"
	case "ARRAY_SUBLINK":
		return "array"
	}
	switch str(child(value, "SQLValueFunction"), "op") {
	case "SVFOP_CURRENT_DATE":
		return "current_date"
	case "SVFOP_CURRENT_TIME", "SVFOP_CURRENT_TIME_N":
		return "current_time"
	case "SVFOP_CURRENT_TIMESTAMP", "SVFOP_CURRENT_TIMESTAMP_N":
		return "current_timestamp"
	case "SVFOP_LOCALTIME", "SVFOP_LOCALTIME_N":
		return "localtime"
	case "SVFOP_LOCALTIMESTAMP", "SVFOP_LOCALTIMESTAMP_N":
		return "localtimestamp"
	case "SVFOP_CURRENT_ROLE":
		return "current_role"
	case "SVFOP_CURRENT_USER":
		return "current_user"
	case "SVFOP_USER":
		return "user"
	case "SVFOP_SESSION_USER":
		return "session_user"
	case "SVFOP_CURRENT_CATALOG":
		return "current_catalog"
	case "SVFOP_CURRENT_SCHEMA":
		return "current_schema"
	}
	if str(child(value, "A_Expr"), "kind") == "AEXPR_NULLIF" {
		return "nullif"
	}
	switch str(child(value, "MinMaxExpr"), "op") {
	case "IS_GREATEST":
		return "greatest"
	case "IS_LEAST":
		return "least"
	}
	switch str(child(value, "XmlExpr"), "op") {
	case "IS_XMLELEMENT":
		return "xmlelement"
	case "IS_XMLPARSE":
		return "xmlparse"
	case "IS_XMLPI":
		return "xmlpi"
	case "IS_XMLCONCAT":
		return "xmlconcat"
	case "IS_XMLFOREST":
		return "xmlforest"
	case "IS_XMLROOT":
		return "xmlroot"
	}
	if child(value, "XmlSerialize") != nil {
		return "xmlserialize"
	}
	// Other expression forms may have their own PostgreSQL labels.
	if child(value, "A_Const") != nil || child(value, "A_Expr") != nil ||
		child(value, "NullTest") != nil || child(value, "BooleanTest") != nil || child(value, "BoolExpr") != nil {
		if fallbackName != "" {
			return fallbackName
		}
		return "?column?"
	}
	return ""
}

func (a *analyzer) valuesRow(values any, s *scope) binding {
	var out binding
	for _, value := range items(values) {
		out.append(a.project(value, "", s))
	}
	for i := range out.columns {
		out.columns[i].name = "column" + strconv.Itoa(i+1)
	}
	return out
}

func cteKeyRefs(b binding, keys any) columnOrigins {
	if b.unknownWidth {
		// Set-operation lineage can shift when a projection's width is unknown.
		return columnOrigins{}
	}
	var origins columnOrigins
	for _, name := range names(keys) {
		refs, hits := b.lookupOrigins(name)
		if hits == 1 {
			origins.append(refs)
		}
	}
	return origins.unique()
}

func cteGeneratedOutputs(b binding, search, cycle node, markRefs columnOrigins) []output {
	var generated []output
	if search != nil {
		generated = append(generated, output{name: str(search, "search_seq_column"), columnOrigins: cteKeyRefs(b, search["search_col_list"])})
	}
	if cycle != nil {
		pathRefs := cteKeyRefs(b, cycle["cycle_col_list"])
		generated = append(generated,
			output{name: str(cycle, "cycle_mark_column"), columnOrigins: pathRefs.merged(markRefs)},
			output{name: str(cycle, "cycle_path_column"), columnOrigins: pathRefs},
		)
	}
	return generated
}

func (a *analyzer) with(n node, s *scope) {
	var pending []*cteBinding
	for _, w := range items(n["ctes"]) {
		c := child(w, "CommonTableExpr")
		name := str(c, "ctename")
		aliases := names(c["aliascolnames"])
		query := child(c, "ctequery")
		search, cycle := child(c, "search_clause"), child(c, "cycle_clause")
		entry := &cteBinding{columns: binding{unknownWidth: true}}
		entry.resolve = func() binding {
			markRefs := a.expr(cycle["cycle_mark_value"], s).merged(a.expr(cycle["cycle_mark_default"], s))
			var b binding
			if sel := child(query, "SelectStmt"); sel != nil && n["recursive"] == true {
				b = a.selectWithAnchor(sel, s, func(origins binding) {
					entry.columns = origins.renamed(aliases)
					entry.generated = cteGeneratedOutputs(entry.columns, search, cycle, markRefs)
				})
			} else {
				b = a.statement(query, s)
			}
			b = b.renamed(aliases)
			entry.generated = cteGeneratedOutputs(b, search, cycle, markRefs)
			return b
		}
		if n["recursive"] == true {
			pending = append(pending, entry)
		} else {
			entry.get() // An ordinary CTE sees only its previously declared siblings.
		}
		s.ctes[name] = entry
	}
	for _, entry := range pending {
		entry.get() // Include dependencies from unreferenced CTEs as well.
	}
}

// Identical syntax in the same SELECT scope binds identically, regardless of
// source location. A shared set of input columns alone does not imply equality.
func (a *analyzer) sameExpression(left, right any, s *scope) bool {
	switch x := left.(type) {
	case node:
		y, ok := right.(node)
		if !ok {
			return false
		}
		if child(x, "SelectStmt") != nil {
			// A nested query can bind unqualified names differently.
			s = nil
		}
		if s != nil && child(x, "ColumnRef") != nil && child(y, "ColumnRef") != nil {
			if slot := a.expressionSlot(x, s); slot != nil && slot == a.expressionSlot(y, s) {
				return true
			}
		}
		for key, val := range x {
			if key != "location" {
				if other, ok := y[key]; !ok || !a.sameExpression(val, other, s) {
					return false
				}
			}
		}
		for key := range y {
			if _, ok := x[key]; key != "location" && !ok {
				return false
			}
		}
		return true
	case []any:
		y, ok := right.([]any)
		return ok && slices.EqualFunc(x, y, func(l, r any) bool { return a.sameExpression(l, r, s) })
	default:
		return left == right
	}
}

func (a *analyzer) expressionSlot(expr node, s *scope) *output {
	cr := child(expr, "ColumnRef")
	parts := names(cr["fields"])
	if len(parts) == 0 || len(parts) > 3 || expandsStar(cr["fields"]) {
		return nil
	}
	name := last(parts)
	var sources []binding
	if len(parts) == 1 {
		if _, variable := a.variables[variableName{name: name}]; variable {
			return nil
		}
		for ; s != nil; s = s.parent {
			if _, hits := s.local(name); hits > 0 {
				sources = s.sources
				break
			}
			if slices.ContainsFunc(s.sources, func(b binding) bool { return b.unknownWidth }) {
				return nil
			}
		}
	} else {
		qual := parts[len(parts)-2]
		var schema string
		if len(parts) == 3 {
			schema = parts[0]
		}
		if _, variable := a.variables[variableName{schema, qual}]; variable {
			return nil
		}
		sources = s.qualified(schema, qual)
		if len(sources) != 1 {
			return nil
		}
	}
	var slot *output
	for _, source := range sources {
		if source.unknownWidth {
			return nil
		}
		for _, col := range source.columns {
			if col.name == name {
				if slot != nil || col.slot == nil {
					return nil
				}
				slot = col.slot
			}
		}
	}
	return slot
}

func (a *analyzer) sameNamedExpressions(b binding, name string, s *scope) bool {
	var first node
	for _, col := range b.columns {
		if col.name != name {
			continue
		}
		if col.expr == nil {
			return false
		}
		if first != nil && !a.sameExpression(first, col.expr, s) {
			return false
		}
		first = col.expr
	}
	return first != nil
}

// A standalone name in ORDER BY or DISTINCT ON prefers a select-list name.
// GROUP BY first checks the local FROM items. Expressions use ordinary scope.
func (a *analyzer) clauseExpr(v any, s *scope, out binding, group bool) {
	if group {
		if set := child(v, "GroupingSet"); set != nil {
			for _, item := range items(set["content"]) {
				a.clauseExpr(item, s, out, true)
			}
			return
		}
		if row := child(v, "RowExpr"); str(row, "row_format") == "COERCE_IMPLICIT_CAST" {
			for _, item := range items(row["args"]) {
				a.clauseExpr(item, s, out, true)
			}
			return
		}
	}
	cr := child(v, "ColumnRef")
	if fields := names(cr["fields"]); len(fields) == 1 && !expandsStar(cr["fields"]) {
		name := fields[0]
		if origins, hits := out.lookupOrigins(name); hits > 0 {
			var localHits int
			if group {
				_, localHits = s.local(name)
			}
			if localHits == 0 {
				if hits > 1 && a.sameNamedExpressions(out, name, s) {
					hits = 1
				}
				a.readReference([]string{name}, num(cr, "location"), origins, hits, nil, false)
				return
			}
		}
	}
	a.expr(v, s)
}

func (a *analyzer) selectStmt(n node, parent *scope) binding {
	return a.selectWithAnchor(n, parent, nil)
}

func (a *analyzer) selectWithAnchor(n node, parent *scope, bindSelf func(binding)) binding {
	s := newScope(parent)
	a.with(child(n, "withClause"), s)
	var out binding
	if op := str(n, "op"); op != "" && op != "SETOP_NONE" {
		out = a.selectStmt(child(n, "larg"), s)
		if bindSelf != nil {
			bindSelf(out)
			if op == "SETOP_UNION" && !out.unknownWidth {
				probe := *a
				probe.lineageOnly = true
				for {
					right := probe.selectStmt(child(n, "rarg"), s)
					if right.unknownWidth || len(out.columns) != len(right.columns) {
						break
					}
					// Only add origins. Each slot can gain each input column once.
					changed := false
					for i, col := range right.columns {
						before := out.columns[i].columnOrigins
						after := before.merged(col.columnOrigins)
						out.columns[i].columnOrigins = after
						changed = changed || len(after.ids) > len(before.ids) || len(after.whole) > len(before.whole)
					}
					if !changed {
						break
					}
					bindSelf(out)
				}
			}
		}
		right := a.selectStmt(child(n, "rarg"), s)
		out.mergeRow(right, op != "SETOP_EXCEPT")
	} else {
		for _, f := range items(n["fromClause"]) {
			b := a.from(obj(f), s)
			s.sources = append(s.sources, b)
		}
		if windows := items(n["windowClause"]); len(windows) > 0 {
			s.windows = make(map[string]columnOrigins, len(windows))
			for _, v := range windows {
				w := child(v, "WindowDef")
				// References can only inherit from an earlier declaration.
				inherited := s.windows[str(w, "refname")]
				s.windows[str(w, "name")] = inherited.merged(a.expr(w, s))
			}
		}
		out = a.outputs(n["targetList"], s)
		for i, row := range items(n["valuesLists"]) {
			values := a.valuesRow(child(row, "List")["items"], s)
			if i == 0 {
				out = values
				continue
			}
			out.mergeRow(values, true)
		}
		for _, item := range items(n["groupClause"]) {
			a.clauseExpr(item, s, out, true)
		}
		for _, key := range []string{"whereClause", "havingClause"} {
			a.expr(n[key], s)
		}
	}
	a.expr(n["limitOffset"], s)
	a.expr(n["limitCount"], s)
	for _, item := range items(n["sortClause"]) {
		a.clauseExpr(child(item, "SortBy")["node"], s, out, false)
	}
	for _, item := range items(n["distinctClause"]) {
		a.clauseExpr(item, s, out, false)
	}
	return out
}
