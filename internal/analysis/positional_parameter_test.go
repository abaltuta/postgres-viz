package analysis

import (
	"fmt"
	"maps"
	"reflect"
	"strings"
	"testing"
	"unicode/utf16"

	"postgres-viz/internal/snapshot"
)

func TestRoutineParameterMetadata(t *testing.T) {
	p := &parser{ctx: t.Context()}
	defer p.close()
	for _, tc := range []struct {
		name, args, declaration string
		params                  []snapshot.CallParameter
		types, relations        []string
		fast                    bool
	}{
		{
			"named, unnamed and default", `"Customer" public.customers, public.orders, limit_rows int DEFAULT 1`,
			"FUNCTION f(%s) RETURNS int",
			[]snapshot.CallParameter{{Name: "Customer", Mode: "i"}, {Mode: "i"}, {Name: "limit_rows", Mode: "i", Defaulted: true}},
			[]string{"101", "102", "23"}, []string{"customers", "orders", ""}, true,
		},
		{
			"procedure output slots", "IN c public.customers, OUT outrow public.orders, INOUT result int",
			"PROCEDURE f(%s)",
			[]snapshot.CallParameter{{Name: "c", Mode: "i"}, {Name: "outrow", Mode: "o"}, {Name: "result", Mode: "b"}},
			[]string{"101", "102", "23"}, []string{"customers", "orders", ""}, true,
		},
		{
			"variadic", "c public.customers, VARIADIC rest int[]",
			"FUNCTION f(%s) RETURNS int",
			[]snapshot.CallParameter{{Name: "c", Mode: "i"}, {Name: "rest", Mode: "v", Variadic: true}},
			[]string{"101", "1007"}, []string{"customers", ""}, true,
		},
		{
			"function output omitted", "IN c public.customers, OUT outrow public.orders, IN n int",
			"FUNCTION f(%s)",
			[]snapshot.CallParameter{{Name: "c", Mode: "i"}, {Name: "n", Mode: "i"}},
			[]string{"101", "102", "23"}, []string{"customers", "orders", ""}, false,
		},
		{
			"table output omitted", "c public.customers",
			"FUNCTION f(%s) RETURNS TABLE(outrow public.orders)",
			[]snapshot.CallParameter{{Name: "c", Mode: "i"}},
			[]string{"101", "102"}, []string{"customers", "orders"}, false,
		},
		{
			"incomplete relation metadata", "c public.customers",
			"FUNCTION f(%s) RETURNS int",
			[]snapshot.CallParameter{{Name: "c", Mode: "i"}},
			[]string{"101"}, []string{}, false,
		},
	} {
		for _, lang := range []string{"sql", "plpgsql"} {
			t.Run(tc.name+"/"+lang, func(t *testing.T) {
				r := snapshot.Routine{
					Name: "f", Args: tc.args, Language: lang,
					Definition: "CREATE " + fmt.Sprintf(tc.declaration, tc.args) + " LANGUAGE " + lang + " AS 'SELECT 1'",
					ArgTypes:   tc.types, ArgRelations: tc.relations,
				}
				s := scopeCatalog()
				s.TypeShapes = map[string]snapshot.TypeShape{"101": {Relation: "customers"}}
				c := index(s, nil)
				legacy := analyzer{catalog: c, p: p, r: r, variables: plVariables{}}
				legacy.parameters()
				if len(legacy.variables) == 0 {
					t.Fatal("no bindings from declaration")
				}
				r.CallParameters = tc.params
				captured := analyzer{catalog: c, p: p, r: r, variables: plVariables{}}
				before := p.count
				captured.parameters()
				if skipped := p.count == before; skipped != tc.fast {
					t.Errorf("skipped declaration parse = %t, want %t", skipped, tc.fast)
				}
				if !reflect.DeepEqual(captured.variables, legacy.variables) {
					t.Errorf("captured bindings = %#v, want %#v", captured.variables, legacy.variables)
				}
			})
		}
	}
}

func TestCompositePositionalParameterEvidence(t *testing.T) {
	const args = "IN o public.orders, OUT result text, IN c public.customers"
	for _, tc := range []struct {
		language, body string
		customer       string
	}{
		{
			language: "sql",
			body:     `SELECT '🧾' || $1."Display Name" || ($2).name`,
			customer: "($2).name",
		},
		{
			language: "plpgsql",
			body: `BEGIN
  result := '🧾' || $1."Display Name" || (( $3 )).name;
END`,
			customer: "(( $3 )).name",
		},
	} {
		t.Run(tc.language, func(t *testing.T) {
			r := snapshot.Routine{
				ID: "f", Name: "describe_rows", Schema: "public", Language: tc.language, Args: args, Body: tc.body,
				Definition: "CREATE FUNCTION describe_rows(" + args + ") LANGUAGE " + tc.language + " AS $$\n" + tc.body + "\n$$",
			}
			s := scopeCatalog()
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
			want := map[string]string{
				"reads|f|orders.Display Name": `$1."Display Name"`,
				"reads|f|customers.name":      tc.customer,
			}
			if len(s.Relationships) != len(want) || len(s.Evidence) != len(want) {
				t.Errorf("relationships: %+v; evidence: %+v", s.Relationships, s.Evidence)
			}
			for _, edge := range s.Relationships {
				if _, ok := want[edge.ID]; !ok || edge.Provenance != "parsed" {
					t.Errorf("unexpected relationship: %+v", edge)
				}
			}
			definition := utf16.Encode([]rune(r.Definition))
			got := map[string]string{}
			for _, e := range s.Evidence {
				if e.OwnerID != r.ID || e.Provenance != "parsed" || e.Start == nil || e.End == nil ||
					*e.Start < 0 || *e.End < *e.Start || *e.End > len(definition) {
					t.Errorf("invalid evidence: %+v", e)
					continue
				}
				ref := string(utf16.Decode(definition[*e.Start:*e.End]))
				if !strings.Contains(e.Snippet, ref) {
					t.Errorf("snippet %q does not contain %q", e.Snippet, ref)
				}
				got[e.RelationshipID] = ref
			}
			if !maps.Equal(got, want) {
				t.Errorf("evidence: got %v, want %v", got, want)
			}
		})
	}
}
