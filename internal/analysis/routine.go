package analysis

import (
	"errors"
	"fmt"
	"maps"
	"regexp"
	"slices"
	"strings"
	"unicode/utf8"
)

var (
	declaredType      = regexp.MustCompile(`(?i)^(` + ident + `)(?:\s*\.\s*(` + ident + `))?(?:%ROWTYPE)?$`)
	conflictDirective = regexp.MustCompile(`(?im)(?:^|\r)\s*#variable_conflict\s+(use_variable|use_column|error)\b`)
)

func folded(s string) string {
	if strings.HasPrefix(s, "\"") {
		return strings.ReplaceAll(s[1:len(s)-1], "\"\"", "\"")
	}
	return asciiLower(s)
}

// The parser worker uses PostgreSQL's default NAMEDATALEN in UTF-8.
const maxIdentifierBytes = 63

func workerIdentifier(s string) string {
	s = folded(s)
	if len(s) <= maxIdentifierBytes {
		return s
	}
	end := maxIdentifierBytes
	for !utf8.RuneStart(s[end]) {
		end--
	}
	return s[:end]
}

// PostgreSQL folds only ASCII letters in unquoted UTF-8 identifiers.
func asciiLower(s string) string {
	return strings.Map(func(r rune) rune {
		if 'A' <= r && r <= 'Z' {
			return r + ('a' - 'A')
		}
		return r
	}, s)
}

type variableName struct{ label, name string }

// A datum can have several known row shapes when a trigger is shared.
// An empty slice denotes a scalar or a record of unknown shape.
type sqlVariable struct {
	rows []string
	typ  string
}

type plVariables map[variableName]sqlVariable

func (v plVariables) bind(label, name string, variable sqlVariable) {
	v[variableName{name: name}] = variable
	if label != "" {
		v[variableName{label, name}] = variable
	}
}

func (a *analyzer) parameters() {
	if a.r.Args == "" || a.r.Definition == "" {
		return
	}
	if a.hasCompleteParameterMetadata() {
		position := 0
		for i, p := range a.r.CallParameters {
			position = a.bindParameter(i, position, p.Name, p.Mode == "o" || p.Mode == "t", nil)
		}
		return
	}
	tree, err := a.p.parse(a.r.Definition, false)
	if err != nil {
		return
	}
	list := statements(tree)
	if len(list) == 0 {
		return
	}
	a.bindParameters(child(list[0], "stmt", "CreateFunctionStmt"))
}

func (a *analyzer) hasCompleteParameterMetadata() bool {
	r := &a.r
	// Function call signatures omit OUT and TABLE slots. Argument types and
	// relations include them, so use the declaration when the lengths differ.
	if len(r.ArgTypes) == 0 || len(r.CallParameters) != len(r.ArgTypes) || len(r.ArgRelations) != len(r.ArgTypes) {
		return false
	}
	for i, p := range r.CallParameters {
		if r.ArgTypes[i] == "" || len(p.Name) > maxIdentifierBytes {
			return false
		}
		switch p.Mode {
		case "i", "o", "b", "v", "t":
		default:
			return false
		}
	}
	return true
}

func (a *analyzer) bindParameters(f node) {
	position := 0
	for i, v := range items(f["parameters"]) {
		p := child(v, "FunctionParameter")
		var rows []string
		if a.r.ArgRelations == nil {
			typ := child(p, "argType")
			if parts := names(typ["names"]); len(parts) > 0 && len(items(typ["arrayBounds"])) == 0 {
				if ids := a.matches(a.relations, parts); len(ids) == 1 {
					rows = ids
				}
			}
		}
		mode := str(p, "mode")
		position = a.bindParameter(i, position, str(p, "name"), mode == "FUNC_PARAM_OUT" || mode == "FUNC_PARAM_TABLE", rows)
	}
}

func (a *analyzer) bindParameter(i, position int, name string, outputOnly bool, rows []string) int {
	var oid string
	if i < len(a.r.ArgTypes) {
		oid = a.r.ArgTypes[i]
		if relation := a.typeShape(oid).Relation; relation != "" {
			rows = []string{relation}
		}
	}
	if len(rows) == 0 && i < len(a.r.ArgRelations) && a.r.ArgRelations[i] != "" {
		rows = []string{a.r.ArgRelations[i]}
	}
	variable := sqlVariable{rows: rows, typ: oid}
	if name != "" {
		a.variables.bind(a.r.Name, name, variable)
	}
	// PL/pgSQL numbers every declared parameter, including output variables.
	if a.r.Language != "sql" || !outputOnly {
		position++
		a.variables.bind(a.r.Name, fmt.Sprintf("$%d", position), variable)
	}
	return position
}

type plDeclaration struct {
	name, label string
	alias       variableName
	datum       node
	rowtype     *rowtypeDecl
	rowRelation string
	initializer [2]int
	record      bool
}

type plWalker struct {
	*analyzer
	// The JSON omits block.initvarnos. Match declarations to their BEGIN
	// and consume blocks in source order, including blocks sharing a line.
	blocks            map[int][][]*plDeclaration
	datums            []any
	triggerRows       map[variableName]string
	bodyOffset, depth int
}

func (w *plWalker) bind(label, name string, variable sqlVariable, triggerRow string) {
	w.variables.bind(label, name, variable)
	for _, key := range []variableName{{name: name}, {label: label, name: name}} {
		if triggerRow != "" {
			if w.triggerRows == nil {
				w.triggerRows = map[variableName]string{}
			}
			w.triggerRows[key] = triggerRow
		} else {
			delete(w.triggerRows, key)
		}
	}
}

const plIdentifier = quotedIdent + `|` + scanIdentStart + `(?:` + scanIdentContinue + `|\$)*`

var (
	plToken     = regexp.MustCompile(plIdentifier + `|\$\d+|<<|>>|\S`)
	plTypeIdent = regexp.MustCompile(`^(?:` + plIdentifier + `)$`)
)

type datumKey struct {
	name string
	line int
}

func (w *plWalker) declarations(masked string) map[datumKey][]*plDeclaration {
	byName := map[datumKey][]*plDeclaration{}
	tokens := plToken.FindAllStringIndex(masked, -1)
	word := func(i int) string {
		if i < 0 || i >= len(tokens) {
			return ""
		}
		return masked[tokens[i][0]:tokens[i][1]]
	}
	var declarations []*plDeclaration
	declaring := false
	line, previous := 1, 0
	directive := false
	start := true
	command := ""
	label := ""
	sqlCases := 0
	for i, t := range tokens {
		gap := masked[previous:t[0]]
		// The PL parser counts LF for datum and block lines. A directive
		// also ends at a bare CR, without advancing that line number.
		line += strings.Count(gap, "\n")
		if directive && strings.ContainsAny(gap, "\r\n") {
			directive = false
		}
		previous = t[0]
		token := asciiLower(word(i))
		if token == "#" && start {
			directive = true
		}
		if directive {
			continue
		}
		atStart := start
		if atStart {
			command = token
		} else if token == "case" && command != "end" {
			sqlCases++
		}
		if sqlCases > 0 {
			if token == "end" {
				sqlCases--
			}
			continue
		}
		// THEN and LOOP open statement lists only in their PL commands.
		// SQL expressions can contain those same tokens and table columns
		// called begin or declare.
		switch token {
		case ";":
			start = true
		case ">>":
			start = command == "<<"
		case "begin", "declare", "else":
			start = atStart
		case "then":
			start = command == "if" || command == "elsif" || command == "case" || command == "when" || command == "exception"
		case "loop":
			start = atStart || command == "for" || command == "foreach" || command == "while"
		default:
			start = false
		}
		if !atStart {
			continue
		}
		if !declaring {
			switch token {
			case "for", "while", "foreach", "loop":
				label = ""
			case "perform", "call":
				w.plCallSites[line] = append(w.plCallSites[line], t[0])
			}
		}
		switch token {
		case "<<":
			if word(i+2) == ">>" {
				label = workerIdentifier(word(i + 1))
			}
		case "exception":
			// The parser creates both handler datums at EXCEPTION, in
			// declaration order, but omits their numbers from the block JSON.
			for _, name := range []string{"sqlstate", "sqlerrm"} {
				key := datumKey{name, line}
				byName[key] = append(byName[key], &plDeclaration{})
			}
		case "for":
			// An integer FOR creates its own datum. Preserve its place in
			// declaration order even if another block reuses its name and line.
			for j := i + 2; j < len(tokens) && word(j) != ";" && !strings.EqualFold(word(j), "loop"); j++ {
				if word(j) == "." && word(j+1) == "." && tokens[j][1] == tokens[j+1][0] {
					key := datumKey{workerIdentifier(word(i + 1)), line + strings.Count(masked[t[0]:tokens[i+1][0]], "\n")}
					byName[key] = append(byName[key], &plDeclaration{})
					break
				}
			}
		case "declare":
			declaring = true
		case "begin":
			w.blocks[line] = append(w.blocks[line], declarations)
			declarations = nil
			declaring = false
			label = ""
		default:
			if !declaring || (word(i-1) != ";" && !strings.EqualFold(word(i-1), "declare")) {
				continue
			}
			d := &plDeclaration{name: workerIdentifier(word(i)), label: label}
			if strings.EqualFold(word(i+1), "alias") && strings.EqualFold(word(i+2), "for") {
				d.alias.name = workerIdentifier(word(i + 3))
				if word(i+4) == "." {
					d.alias.label, d.alias.name = d.alias.name, workerIdentifier(word(i+5))
				}
			} else {
				d.rowtype = declaredRowtype(tokens, word, i+1)
				d.initializer = recordInitializer(tokens, word, i+1)
				key := datumKey{d.name, line}
				byName[key] = append(byName[key], d)
			}
			declarations = append(declarations, d)
		}
	}
	return byName
}

// The parser worker omits defaults on RECORD datums. Keep the original value
// range from the matching declaration, where literals and comments are masked.
func recordInitializer(tokens [][]int, word func(int) string, i int) [2]int {
	if strings.EqualFold(word(i), "constant") {
		i++
	}
	if workerIdentifier(word(i)) == "pg_catalog" && word(i+1) == "." {
		i += 2
	}
	if workerIdentifier(word(i)) != "record" {
		return [2]int{}
	}
	i++
	if strings.EqualFold(word(i), "not") && strings.EqualFold(word(i+1), "null") {
		i += 2
	}
	start := 0
	switch {
	case word(i) == "=" || strings.EqualFold(word(i), "default"):
		start = tokens[i][1]
	case word(i) == ":" && word(i+1) == "=" && tokens[i][1] == tokens[i+1][0]:
		i++
		start = tokens[i][1]
	default:
		return [2]int{}
	}
	for i++; i < len(tokens); i++ {
		if word(i) == ";" {
			return [2]int{start, tokens[i][0]}
		}
	}
	return [2]int{}
}

func (w *plWalker) localVariables(f node, masked string, byName map[datumKey][]*plDeclaration) {
	a := w.analyzer
	a.conflict = "error"
	switch setting := asciiLower(a.r.VariableConflict); setting {
	case "use_variable", "use_column":
		a.conflict = setting
	}
	if m := conflictDirective.FindStringSubmatch(masked); m != nil {
		a.conflict = strings.ToLower(m[1])
	}
	w.datums = items(f["datums"])
	scoped := map[int]bool{}
	visitDMLTree(f["action"], func(n node) {
		if rec := child(n, "PLpgSQL_stmt_forc", "var", "PLpgSQL_rec"); rec != nil {
			scoped[num(rec, "dno")] = true
		}
	})
	for _, d := range w.datums {
		for _, field := range w.cursorFields(child(d, "PLpgSQL_var")) {
			scoped[num(obj(field), "varno")] = true
		}
	}
	for i, d := range w.datums {
		if scoped[i] {
			continue
		}
		v := child(d, "PLpgSQL_rec")
		record := v != nil
		if !record {
			v = child(d, "PLpgSQL_var")
		}
		if v == nil {
			continue
		}
		name := str(v, "refname")
		_, exists := a.variables[variableName{name: name}]
		line := num(v, "lineno")
		if exists && line == 0 {
			continue
		}
		if len(a.triggerRels) > 0 && line == 0 && (i == num(f, "new_varno") || i == num(f, "old_varno")) {
			w.bind(a.r.Name, name, sqlVariable{rows: a.triggerRels}, name)
			continue
		}
		key := datumKey{name, line}
		if group := byName[key]; len(group) > 0 {
			group[0].datum = v
			group[0].record = record
			byName[key] = group[1:]
		} else {
			w.bind("", name, sqlVariable{rows: a.declarationRows(v)}, "")
			w.fragments(v, false)
		}
	}
}

func (w *plWalker) cursorFields(v node) []any {
	if v["cursor_explicit_expr"] == nil {
		return nil
	}
	row := num(v, "cursor_explicit_argrow")
	if row < 0 {
		return nil
	}
	return items(child(w.datums[row], "PLpgSQL_row")["fields"])
}

func (a *analyzer) declarationRows(v node) []string {
	parts := declaredType.FindStringSubmatch(strings.TrimSpace(str(child(v, "datatype", "PLpgSQL_type"), "typname")))
	if parts == nil || num(v, "lineno") == 0 {
		return nil
	}
	typ, schema := folded(parts[1]), ""
	if parts[2] != "" {
		schema, typ = typ, folded(parts[2])
	}
	if id := a.rel(typ, schema); id != "" {
		return []string{id}
	}
	return nil
}

func (a *analyzer) localDeclarationRows(d *plDeclaration) []string {
	if d.rowtype == nil {
		return a.declarationRows(d.datum)
	}
	id := d.rowRelation
	if id == "" {
		id = a.declaredRowRelation(d.rowtype)
	}
	if id != "" {
		return []string{id}
	}
	return nil
}
func (a *analyzer) analyze() error {
	a.parameters()
	if a.r.Language == "sql" {
		if a.r.Body == "" {
			return nil
		}
		tree, err := a.p.parse(a.r.Body, false)
		if err != nil {
			return err
		}
		a.source(a.r.Body, 0, true)
		a.query(tree)
		return nil
	}
	masked := maskSQL(a.r.Body)
	a.plCallSites = make(map[int][]int)
	bodyOffset := strings.Index(a.r.Definition, a.r.Body)
	if bodyOffset != strings.LastIndex(a.r.Definition, a.r.Body) {
		bodyOffset = -1
	}
	w := &plWalker{analyzer: a, blocks: map[int][][]*plDeclaration{}, bodyOffset: bodyOffset}
	byName := w.declarations(masked)
	tree, err := a.p.parse(a.r.Definition, true)
	var recovered map[*plDeclaration]string
	initialErr := err
	if err != nil {
		tree, recovered, err = a.retryRowtype(err, byName)
		if err != nil {
			return err
		}
	}
	funcs := items(tree)
	if len(funcs) == 0 {
		return errors.New("empty PL/pgSQL parse")
	}
	f := child(funcs[0], "PLpgSQL_function")
	w.localVariables(f, masked, byName)
	if !a.restoreRowtypes(f, recovered) {
		return initialErr
	}
	if len(a.triggerRels) > 0 {
		w.triggerWrites(f)
	}
	w.fragments(f["action"], false)
	return nil
}

func (a *plWalker) triggerWrites(f node) {
	newVar, oldVar := num(f, "new_varno"), num(f, "old_varno")
	write := func(target node, key string) {
		if no, ok := target[key].(float64); ok {
			a.triggerDatumWrite(int(no), newVar, oldVar)
		}
	}
	writeTarget := func(target node) {
		write(child(target, "PLpgSQL_rec"), "dno")
		for _, field := range items(child(target, "PLpgSQL_row")["fields"]) {
			write(obj(field), "varno")
		}
	}
	visitDMLTree(f["action"], func(n node) {
		for kind, value := range n {
			stmt := obj(value)
			switch kind {
			case "PLpgSQL_stmt_assign", "PLpgSQL_stmt_foreach_a":
				write(stmt, "varno")
			case "PLpgSQL_stmt_execsql", "PLpgSQL_stmt_dynexecute", "PLpgSQL_stmt_fetch":
				writeTarget(child(stmt, "target"))
			case "PLpgSQL_stmt_fors", "PLpgSQL_stmt_dynfors":
				writeTarget(child(stmt, "var"))
			case "PLpgSQL_stmt_getdiag":
				for _, item := range items(stmt["diag_items"]) {
					write(child(item, "PLpgSQL_diag_item"), "target")
				}
			}
		}
	})
}

func (a *plWalker) triggerDatumWrite(target, newVar, oldVar int) {
	if target == newVar {
		a.triggerRowWrite()
		return
	}
	if field := child(a.datums[target], "PLpgSQL_recfield"); field != nil {
		parent := num(field, "recparentno")
		if parent == newVar || parent == oldVar {
			a.triggerFieldWrite(str(field, "fieldname"))
		}
	}
}

func (a *analyzer) triggerRowWrite() {
	// Replacing NEW can change any column of the returned row.
	for _, rel := range a.triggerRels {
		for _, column := range a.cols[rel] {
			a.addEdge("modifies", column.ID, "fallback")
		}
	}
}

func (a *analyzer) triggerFieldWrite(name string) {
	for _, rel := range a.triggerRels {
		ids, _ := a.base(rel).lookup(name)
		for _, id := range ids {
			// Applying an assignment to a stored row depends on the trigger
			// event, timing and returned value.
			a.addEdge("modifies", id, "fallback")
		}
	}
}

var recordCopy = regexp.MustCompile(`^\s*(` + ident + `)\s*:?=\s*(` + ident + `)\s*$`)

// A before-row trigger can return a modified local copy. Track a straight
// line of assignments in its outer block. Another statement can overwrite
// the record (including through INTO) or transfer control.
func (a *plWalker) returnedTriggerCopy(body []any, initialCopies map[int]bool) {
	copyNo := -1
	var fields []string
	for _, v := range body {
		if ret := child(v, "PLpgSQL_stmt_return"); ret != nil {
			if copyNo >= 0 {
				expr := strings.TrimSpace(str(child(ret, "expr", "PLpgSQL_expr"), "query"))
				if plTypeIdent.MatchString(expr) && workerIdentifier(expr) == str(child(a.datums[copyNo], "PLpgSQL_rec"), "refname") {
					for _, field := range fields {
						a.triggerFieldWrite(field)
					}
				}
			}
			return
		}
		stmt := child(v, "PLpgSQL_stmt_assign")
		if stmt != nil {
			target := num(stmt, "varno")
			if field := child(a.datums[target], "PLpgSQL_recfield"); field != nil {
				parent := num(field, "recparentno")
				if parent == copyNo || initialCopies[parent] {
					initialCopies = nil
					copyNo = parent
					fields = append(fields, str(field, "fieldname"))
					continue
				}
			}
		}
		copyNo, fields = -1, nil
		initialCopies = nil
		if stmt == nil {
			continue
		}
		target := num(stmt, "varno")
		rec := child(a.datums[target], "PLpgSQL_rec")
		if rec == nil || num(rec, "lineno") == 0 {
			continue
		}
		m := recordCopy.FindStringSubmatch(maskSQL(str(child(stmt, "expr", "PLpgSQL_expr"), "query")))
		if m == nil || workerIdentifier(m[1]) != str(rec, "refname") {
			continue
		}
		if a.triggerRows[variableName{name: workerIdentifier(m[2])}] != "" {
			copyNo = target
		}
	}
}

// Each PL expression carries its PostgreSQL raw parse mode, including whether
// a complete assignment or just its value is present.
func (a *plWalker) fragments(v any, dynamic bool) {
	switch n := v.(type) {
	case []any:
		for _, item := range n {
			a.fragments(item, dynamic)
		}
	case map[string]any:
		if ret := child(n, "PLpgSQL_stmt_return"); ret != nil && a.r.Returns == "trigger" {
			value := str(child(ret, "expr", "PLpgSQL_expr"), "query")
			switch strings.ToLower(strings.TrimSpace(value)) {
			case "old", "new":
				return
			}
		}
		if block := child(n, "PLpgSQL_stmt_block"); block != nil {
			a.block(block)
			return
		}
		if stmt := child(n, "PLpgSQL_stmt_if"); stmt != nil {
			for _, key := range []string{"cond", "then_body", "elsif_list", "else_body"} {
				a.fragments(stmt[key], false)
			}
			return
		}
		if e := child(n, "PLpgSQL_expr"); e != nil {
			a.fragment(str(e, "query"), num(e, "parseMode"), dynamic, 0, "", -1)
			return
		}
		for _, k := range slices.Sorted(maps.Keys(n)) {
			switch k {
			case "PLpgSQL_stmt_fori", "PLpgSQL_stmt_forc":
				stmt := obj(n[k])
				for _, key := range []string{"lower", "upper", "step", "argquery"} {
					a.fragments(stmt[key], false)
				}
				outer := a.variables
				outerTriggerRows := a.triggerRows
				a.variables = maps.Clone(outer)
				a.triggerRows = maps.Clone(outerTriggerRows)
				v := child(stmt, "var", "PLpgSQL_var")
				if k == "PLpgSQL_stmt_forc" {
					v = child(stmt, "var", "PLpgSQL_rec")
				}
				a.bind(str(stmt, "label"), str(v, "refname"), sqlVariable{}, "")
				a.fragments(stmt["body"], false)
				a.variables = outer
				a.triggerRows = outerTriggerRows
			case "PLpgSQL_stmt_perform", "PLpgSQL_stmt_call":
				stmt := obj(n[k])
				expr := child(stmt, "expr", "PLpgSQL_expr")
				a.fragment(str(expr, "query"), num(expr, "parseMode"), false, num(stmt, "lineno"), strings.TrimPrefix(k, "PLpgSQL_stmt_"), -1)
			case "PLpgSQL_stmt_dynexecute", "PLpgSQL_stmt_dynfors":
				stmt := obj(n[k])
				for _, key := range slices.Sorted(maps.Keys(stmt)) {
					a.fragments(stmt[key], key == "query")
				}
			default:
				a.fragments(n[k], k == "dynquery")
			}
		}
	}
}

func (a *plWalker) block(block node) {
	line := num(block, "lineno")
	outer := a.variables
	outerTriggerRows := a.triggerRows
	var initialCopies map[int]bool
	if groups := a.blocks[line]; len(groups) > 0 {
		a.blocks[line] = groups[1:]
		if len(groups[0]) > 0 {
			a.variables = maps.Clone(outer)
			a.triggerRows = maps.Clone(outerTriggerRows)
		}
		for _, d := range groups[0] {
			if d.alias.name != "" {
				if variable, ok := a.variables[d.alias]; ok {
					a.bind(str(block, "label"), d.name, variable, a.triggerRows[d.alias])
				}
			} else if d.datum != nil {
				blockVars := a.variables
				blockTriggerRows := a.triggerRows
				if fields := a.cursorFields(d.datum); len(fields) > 0 {
					a.variables = maps.Clone(blockVars)
					a.triggerRows = maps.Clone(blockTriggerRows)
					for _, field := range fields {
						a.bind("", str(obj(field), "name"), sqlVariable{}, "")
					}
				}
				a.fragments(d.datum, false)
				if d.record {
					initializer := str(child(d.datum, "default_val", "PLpgSQL_expr"), "query")
					if start, end := d.initializer[0], d.initializer[1]; initializer == "" && end > start {
						initializer = a.r.Body[start:end]
						offset := -1
						if a.bodyOffset >= 0 {
							offset = a.bodyOffset + start
						}
						a.fragment(initializer, 2, false, 0, "", offset)
					}
					ref := strings.TrimSpace(maskSQL(initializer))
					if a.depth == 0 && len(a.triggerRows) > 0 && plTypeIdent.MatchString(ref) && a.triggerRows[variableName{name: workerIdentifier(ref)}] != "" {
						if initialCopies == nil {
							initialCopies = map[int]bool{}
						}
						initialCopies[num(d.datum, "dno")] = true
					}
				}
				a.variables = blockVars
				a.triggerRows = blockTriggerRows
				a.bind(str(block, "label"), d.name, sqlVariable{rows: a.localDeclarationRows(d)}, "")
			}
		}
	}
	if a.depth == 0 && len(a.triggerRels) > 0 {
		a.returnedTriggerCopy(items(block["body"]), initialCopies)
	}
	a.depth++
	a.fragments(block["body"], false)
	if exceptions := block["exceptions"]; exceptions != nil {
		a.variables = maps.Clone(a.variables)
		a.triggerRows = maps.Clone(a.triggerRows)
		a.bind("", "sqlstate", sqlVariable{}, "")
		a.bind("", "sqlerrm", sqlVariable{}, "")
		a.fragments(exceptions, false)
	}
	a.depth--
	a.variables = outer
	a.triggerRows = outerTriggerRows
}

// The PL parser rewrites PERFORM to SELECT and gives statements line numbers.
// Match their actual argument text on that line, consuming each occurrence
// once so repeated calls on the same line can be distinguished.
func (a *plWalker) callStatementSource(sql string, line int, command string) {
	prefix := len(command)
	if command == "perform" {
		prefix = len("SELECT")
	}
	if len(sql) <= prefix {
		return
	}
	tail := strings.TrimLeft(sql[prefix:], sqlWhitespace)
	if tail == "" || a.bodyOffset < 0 {
		return
	}
	for i, start := range a.plCallSites[line] {
		body := a.r.Body[start:]
		if len(body) < len(command) || !strings.EqualFold(body[:len(command)], command) {
			continue
		}
		args := strings.TrimLeft(body[len(command):], sqlWhitespace)
		after, match := strings.CutPrefix(args, tail)
		if !match || !strings.HasPrefix(trimSQLTrivia(after), ";") {
			continue
		}
		a.sql = tail
		a.delta = -(len(sql) - len(tail))
		a.offset = a.bodyOffset + start + len(body) - len(args)
		a.plCallSites[line] = slices.Delete(a.plCallSites[line], i, i+1)
		return
	}
}

func (a *plWalker) fragment(sql string, mode int, dynamic bool, line int, command string, offset int) {
	if mode >= 3 {
		if err := a.assignment(sql); err != nil {
			a.diagnostic("missing", "PL/pgSQL expression", clip(sql, 240), nil)
		}
		return
	}
	input := sql
	delta := 0
	if mode >= 2 {
		input = "SELECT " + input
		delta -= len("SELECT ")
	}
	tree, err := a.p.parse(input, false)
	if err == nil {
		a.source(sql, delta, command != "perform")
		if offset >= 0 {
			a.offset = offset
		}
		if command != "" {
			a.callStatementSource(sql, line, command)
		}
		stmts := statements(tree)
		if command == "call" && len(stmts) == 1 {
			if f := child(stmts[0], "stmt", "CallStmt", "funccall"); f != nil {
				a.call(f)
				return
			}
		}
		a.query(tree)
		if !dynamic || a.literalCommand(tree, sql) {
			return
		}
	}
	label := "PL/pgSQL expression"
	if dynamic {
		label = "EXECUTE"
	}
	a.diagnostic("missing", label, clip(sql, 240), nil)
}

func (a *analyzer) literalCommand(tree any, expression string) bool {
	stmts := statements(tree)
	if len(stmts) != 1 {
		return false
	}
	targets := items(child(stmts[0], "stmt", "SelectStmt")["targetList"])
	if len(targets) != 1 {
		return false
	}
	val := child(targets[0], "ResTarget", "val", "A_Const", "sval")
	command, ok := val["sval"].(string)
	if !ok {
		return false
	}
	parsed, err := a.p.parse(command, false)
	if err != nil {
		return false
	}
	// EXECUTE has its own SQL namespace and receives values only through USING.
	dynamic := *a
	dynamic.variables, dynamic.triggerRels = nil, nil
	dynamic.source(command, 0, strings.Contains(expression, command))
	dynamic.query(parsed)
	return true
}
