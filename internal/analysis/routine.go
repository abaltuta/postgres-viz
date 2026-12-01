package analysis

import (
	"errors"
	"fmt"
	"maps"
	"regexp"
	"slices"
	"strings"
)

var (
	declaredType      = regexp.MustCompile(`(?i)^(` + ident + `)(?:\s*\.\s*(` + ident + `))?(?:%ROWTYPE)?$`)
	conflictDirective = regexp.MustCompile(`(?im)^\s*#variable_conflict\s+(use_variable|use_column|error)\b`)
)

func folded(s string) string {
	if strings.HasPrefix(s, "\"") {
		return strings.ReplaceAll(s[1:len(s)-1], "\"\"", "\"")
	}
	return asciiLower(s)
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
type plVariables map[variableName][]string

func (v plVariables) bind(label, name string, rows []string) {
	v[variableName{name: name}] = rows
	if label != "" {
		v[variableName{label, name}] = rows
	}
}

func (a *analyzer) parameters() {
	if a.r.Args == "" || a.r.Definition == "" {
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

func (a *analyzer) bindParameters(f node) {
	count := 0
	for _, v := range items(f["parameters"]) {
		p := child(v, "FunctionParameter")
		typ := child(p, "argType")
		parts := names(typ["names"])
		var rows []string
		if len(parts) > 0 && len(items(typ["arrayBounds"])) == 0 {
			id := a.matches(a.relations, parts)
			if len(id) == 1 {
				rows = id
			}
		}
		if name := str(p, "name"); name != "" {
			a.variables.bind(a.r.Name, name, rows)
		}
		mode := str(p, "mode")
		// PL/pgSQL numbers every declared parameter, including output variables.
		if a.r.Language == "sql" && (mode == "FUNC_PARAM_OUT" || mode == "FUNC_PARAM_TABLE") {
			continue
		}
		count++
		a.variables.bind(a.r.Name, fmt.Sprintf("$%d", count), rows)
	}
}

type plDeclaration struct {
	name, alias string
	datum       node
	rowtype     *rowtypeDecl
}

type plWalker struct {
	*analyzer
	// The JSON omits block.initvarnos. Match declarations to their BEGIN
	// and consume blocks in source order, including blocks sharing a line.
	blocks map[int][][]*plDeclaration
	datums []any
}

var plToken = regexp.MustCompile(ident + `|\$\d+|<<|>>|\S`)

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
	line, previous, directive := 1, 0, 0
	start := true
	command := ""
	sqlCases := 0
	for i, t := range tokens {
		line += strings.Count(masked[previous:t[0]], "\n")
		previous = t[0]
		token := asciiLower(word(i))
		if token == "#" && start {
			directive = line
		}
		if directive == line {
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
		switch token {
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
					key := datumKey{folded(word(i + 1)), line + strings.Count(masked[t[0]:tokens[i+1][0]], "\n")}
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
		default:
			if !declaring || (word(i-1) != ";" && !strings.EqualFold(word(i-1), "declare")) {
				continue
			}
			d := &plDeclaration{name: folded(word(i))}
			if strings.EqualFold(word(i+1), "alias") && strings.EqualFold(word(i+2), "for") {
				d.alias = folded(word(i + 3))
			} else {
				d.rowtype = declaredRowtype(tokens, word, i+1)
				key := datumKey{d.name, line}
				byName[key] = append(byName[key], d)
			}
			declarations = append(declarations, d)
		}
	}
	return byName
}

func (w *plWalker) localVariables(f node, masked string, byName map[datumKey][]*plDeclaration) {
	a := w.analyzer
	a.conflict = "error"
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
		v := child(d, "PLpgSQL_var")
		if v == nil {
			v = child(d, "PLpgSQL_rec")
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
			a.variables.bind(a.r.Name, name, a.triggerRels)
			continue
		}
		key := datumKey{name, line}
		if group := byName[key]; len(group) > 0 {
			group[0].datum = v
			byName[key] = group[1:]
		} else {
			a.variables.bind("", name, a.declarationRows(v))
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
	line, previous := 1, 0
	for _, span := range callIdentifier.FindAllStringIndex(masked, -1) {
		token := masked[span[0]:span[1]]
		if !strings.EqualFold(token, "perform") && !strings.EqualFold(token, "call") {
			continue
		}
		line += strings.Count(masked[previous:span[0]], "\n")
		a.plCallSites[line] = append(a.plCallSites[line], span[0])
		previous = span[0]
	}
	w := &plWalker{analyzer: a, blocks: map[int][][]*plDeclaration{}}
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
	datums := items(f["datums"])
	visitDMLTree(f["action"], func(n node) {
		stmt := child(n, "PLpgSQL_stmt_assign")
		if stmt == nil {
			return
		}
		field := child(datums[num(stmt, "varno")], "PLpgSQL_recfield")
		if field == nil {
			return
		}
		parent := num(field, "recparentno")
		if parent != num(f, "new_varno") && parent != num(f, "old_varno") {
			return
		}
		a.triggerFieldWrite(str(field, "fieldname"))
	})
	block := child(f, "action", "PLpgSQL_stmt_block")
	groups := a.blocks[num(block, "lineno")]
	if len(groups) == 0 {
		return
	}
	a.returnedTriggerCopy(datums, groups[0], items(block["body"]))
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
func (a *analyzer) returnedTriggerCopy(datums []any, declarations []*plDeclaration, body []any) {
	copyNo := -1
	var fields []string
	for _, v := range body {
		if ret := child(v, "PLpgSQL_stmt_return"); ret != nil {
			if copyNo >= 0 {
				expr := strings.TrimSpace(str(child(ret, "expr", "PLpgSQL_expr"), "query"))
				if fallbackIdentifier.MatchString(expr) && folded(expr) == str(child(datums[copyNo], "PLpgSQL_rec"), "refname") {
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
			field := child(datums[target], "PLpgSQL_recfield")
			if field != nil && num(field, "recparentno") == copyNo {
				fields = append(fields, str(field, "fieldname"))
				continue
			}
		}
		copyNo, fields = -1, nil
		if stmt == nil {
			continue
		}
		target := num(stmt, "varno")
		rec := child(datums[target], "PLpgSQL_rec")
		if rec == nil || num(rec, "lineno") == 0 {
			continue
		}
		m := recordCopy.FindStringSubmatch(maskSQL(str(child(stmt, "expr", "PLpgSQL_expr"), "query")))
		if m == nil || folded(m[1]) != str(rec, "refname") {
			continue
		}
		source := folded(m[2])
		if (source == "new" || source == "old") && !slices.ContainsFunc(declarations, func(d *plDeclaration) bool { return d.name == source }) {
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
			a.fragment(str(e, "query"), num(e, "parseMode"), dynamic, 0, "")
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
				a.variables = maps.Clone(outer)
				v := child(stmt, "var", "PLpgSQL_var")
				if k == "PLpgSQL_stmt_forc" {
					v = child(stmt, "var", "PLpgSQL_rec")
				}
				a.variables.bind(str(stmt, "label"), str(v, "refname"), nil)
				a.fragments(stmt["body"], false)
				a.variables = outer
			case "PLpgSQL_stmt_perform", "PLpgSQL_stmt_call":
				stmt := obj(n[k])
				expr := child(stmt, "expr", "PLpgSQL_expr")
				a.fragment(str(expr, "query"), num(expr, "parseMode"), false, num(stmt, "lineno"), strings.TrimPrefix(k, "PLpgSQL_stmt_"))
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
	if groups := a.blocks[line]; len(groups) > 0 {
		a.blocks[line] = groups[1:]
		if len(groups[0]) > 0 {
			a.variables = maps.Clone(outer)
		}
		for _, d := range groups[0] {
			if d.alias != "" {
				if rows, ok := a.variables[variableName{name: d.alias}]; ok {
					a.variables.bind(str(block, "label"), d.name, rows)
				}
			} else if d.datum != nil {
				blockVars := a.variables
				if fields := a.cursorFields(d.datum); len(fields) > 0 {
					a.variables = maps.Clone(blockVars)
					for _, field := range fields {
						a.variables.bind("", str(obj(field), "name"), nil)
					}
				}
				a.fragments(d.datum, false)
				a.variables = blockVars
				a.variables.bind(str(block, "label"), d.name, a.declarationRows(d.datum))
			}
		}
	}
	a.fragments(block["body"], false)
	if exceptions := block["exceptions"]; exceptions != nil {
		a.variables = maps.Clone(a.variables)
		a.variables.bind("", "sqlstate", nil)
		a.variables.bind("", "sqlerrm", nil)
		a.fragments(exceptions, false)
	}
	a.variables = outer
}

// The PL parser rewrites PERFORM to SELECT and gives statements line numbers.
// Match their actual argument text on that line, consuming each occurrence
// once so repeated calls on the same line can be distinguished.
func (a *analyzer) callStatementSource(sql string, line int, command string) {
	const sqlWhitespace = " \t\n\r\f\v"
	prefix := len(command)
	if command == "perform" {
		prefix = len("SELECT")
	}
	if len(sql) <= prefix {
		return
	}
	tail := strings.TrimLeft(sql[prefix:], sqlWhitespace)
	bodyStart := strings.Index(a.r.Definition, a.r.Body)
	if tail == "" || bodyStart < 0 || bodyStart != strings.LastIndex(a.r.Definition, a.r.Body) {
		return
	}
	for i, start := range a.plCallSites[line] {
		body := a.r.Body[start:]
		if len(body) < len(command) || !strings.EqualFold(body[:len(command)], command) {
			continue
		}
		args := strings.TrimLeft(body[len(command):], sqlWhitespace)
		after, match := strings.CutPrefix(args, tail)
		if !match || !strings.HasPrefix(strings.TrimLeft(after, sqlWhitespace), ";") {
			continue
		}
		a.sql = tail
		a.delta = -(len(sql) - len(tail))
		a.offset = bodyStart + start + len(body) - len(args)
		a.plCallSites[line] = slices.Delete(a.plCallSites[line], i, i+1)
		return
	}
}

func (a *analyzer) fragment(sql string, mode int, dynamic bool, line int, command string) {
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
		a.source(sql, delta, true)
		if command != "" {
			a.callStatementSource(sql, line, command)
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
