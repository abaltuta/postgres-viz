package analysis

import (
	"encoding/json"
	"maps"
	"regexp"
	"slices"
)

func (a *analyzer) jsonTable(r node, s *scope) binding {
	context := a.expr([]any{r["context_item"], r["pathspec"]}, s)
	passing := make(map[string]columnOrigins, len(items(r["passing"])))
	for _, item := range items(r["passing"]) {
		arg := child(item, "JsonArgument")
		passing[str(arg, "name")] = a.expr(arg["val"], s)
	}
	row := context.merged(jsonPathPassing(r, passing))
	common := row.merged(a.expr(r["on_error"], s))
	b := a.jsonTableOutputs(r["columns"], common, passing, s)
	b.rowExistence = row
	b.rowCount = b.rowCount.merged(b.rowExistence)
	return b
}

func (a *analyzer) jsonTableOutputs(columns any, common columnOrigins, passing map[string]columnOrigins, s *scope) binding {
	var b binding
	for _, item := range items(columns) {
		c := child(item, "JsonTableColumn")
		switch str(c, "coltype") {
		case "JTC_NESTED":
			refs := a.expr(c["pathspec"], s).merged(jsonPathPassing(c, passing))
			nested := a.jsonTableOutputs(c["columns"], common.merged(refs), passing, s)
			b.append(nested)
			// A nested path can add rows, but a parent row survives when it has no matches.
			b.rowCount = b.rowCount.merged(nested.rowCount).merged(refs)
		case "JTC_FOR_ORDINALITY":
			b.columns = append(b.columns, output{name: str(c, "name")})
		default:
			refs := common.merged(a.expr(c, s)).merged(jsonPathPassing(c, passing))
			b.columns = append(b.columns, output{name: str(c, "name"), columnOrigins: refs})
		}
	}
	return b
}

// Match JSONPath comments, strings and variable tokens. The first two keep
// dollar signs in literal text from being treated as references.
var jsonPathTokens = regexp.MustCompile(`/\*(?:[^*]|\*+[^*/])*\*+/|\$?"(?:[^"\\]|\\.)*"|\$[^?%$.\[\]{}()|&!=<>@#,*:/+\\" \t\n\r\f-]+`)

func jsonPathPassing(r node, passing map[string]columnOrigins) columnOrigins {
	var refs columnOrigins
	if len(passing) == 0 || r["pathspec"] == nil {
		return refs
	}
	path, literal := child(r, "pathspec", "string", "A_Const", "sval")["sval"].(string)
	if !literal {
		return allJSONPathPassing(passing)
	}
	for _, token := range jsonPathTokens.FindAllString(path, -1) {
		if token[0] != '$' {
			continue
		}
		name := token[1:]
		if name[0] == '"' {
			if err := json.Unmarshal([]byte(name), &name); err != nil {
				return allJSONPathPassing(passing)
			}
		}
		refs.append(passing[name])
	}
	return refs.unique()
}

func allJSONPathPassing(passing map[string]columnOrigins) columnOrigins {
	var refs columnOrigins
	for _, name := range slices.Sorted(maps.Keys(passing)) {
		refs.append(passing[name])
	}
	return refs.unique()
}
