package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestNativeScopeResolution(t *testing.T) {
	s := scopeCatalog()
	s.TypeShapes = map[string]snapshot.TypeShape{"10000": {Relation: "orders", Array: "10001"}, "10001": {Element: "10000"}, "10002": {Base: "10000"}}
	s.ImplicitRowCasts = map[string][]string{"10000": {"10003"}}
	s.RelationTypes = map[string]string{"orders": "10000"}
	s.ColumnTypes = map[string]string{"customers.id": "10000", "customers.name": "10002", "audit.id": "10000"}
	s.CallTypes = map[string]map[string]string{"orders": {"public": "10000"}}
	var routines []snapshot.Routine
	for _, signature := range []struct {
		id, name, args, result string
		defaulted              bool
	}{
		{"total_text", "total", "25", "", false},
		{"customer_id_row", "customer_id", "10000", "", false},
		{"customer_id_cast", "customer_id", "10003", "", false},
		{"customer_id_text", "customer_id", "25", "", false},
		{"method_row", "method", "10000", "", false},
		{"method_cast", "method", "10003", "", false},
		{"method_poly", "method", "2283", "", false},
		{"default_row", "default_method", "10000 23", "", true},
		{"poly_row", "poly", "2283", "", false},
		{"poly_text", "poly", "25", "", false},
		{"next_row", "next_row", "10000", "10000", false},
		{"method_record", "method_record", "2249", "", false},
		{"method_nonarray", "method_nonarray", "2776", "", false},
		{"method_compatible", "method_compatible", "5077", "", false},
		{"domain_exact", "domain_method", "10002", "", false},
		{"domain_base", "domain_method", "10000", "", false},
		{"domain_poly", "domain_method", "5077", "", false},
		{"ambiguous_element", "ambiguous_method", "2283", "", false},
		{"ambiguous_record", "ambiguous_method", "2249", "", false},
		{"ambiguous_cast", "ambiguous_method", "10003", "", false},
		{"row_label_poly", "row_label", "2283", "23", false},
		{"record_dispatch", "dispatch", "2249", "23", false},
		{"named_dispatch", "dispatch", "10000", "23", false},
		{"echo", "echo_arg", "2283", "2283", false},
		{"pick_row", "pick", "10000", "23", false},
		{"pick_domain", "pick", "10002", "23", false},
		{"echo_pair", "echo_pair", "2283 2283", "2283", false},
		{"variadic_total", "var_total", "10001", "", false},
		{"variadic_method", "variadic_method", "10001", "", false},
		{"variadic_exact_tie", "method", "10001", "", false},
	} {
		s.Objects = append(s.Objects, snapshot.Object{ID: signature.id, Name: signature.name, Schema: "public", Kind: "function"})
		params := make([]snapshot.CallParameter, len(strings.Fields(signature.args)))
		for i := range params {
			params[i].Mode = "i"
		}
		if signature.defaulted {
			params[len(params)-1].Defaulted = true
		}
		var variadicType string
		if strings.HasPrefix(signature.id, "variadic_") {
			params[0] = snapshot.CallParameter{Mode: "v", Variadic: true}
			variadicType = "10000"
		}
		routines = append(routines, snapshot.Routine{
			ID: signature.id, Name: signature.name, Schema: "public", InputTypes: &signature.args,
			CallParameters: params, ReturnType: signature.result, VariadicType: variadicType,
		})
	}
	cases := []struct {
		name, sql, want string
	}{
		{"field only", "SELECT id(o) FROM orders o", "reads orders.id"},
		{"field before unrelated overload", "SELECT total(o) FROM orders o", "reads orders.total"},
		{"expanded variadic before field", "SELECT var_total(o) FROM orders o(k, var_total)", "calls variadic_total|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"dot field before variadic", "SELECT o.var_total FROM orders o(k, var_total)", "reads orders.total"},
		{"dot variadic method", "SELECT o.variadic_method FROM orders o", "calls variadic_method|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"aliased field projection", "SELECT amount(o) FROM orders o(key, amount, cust, label)", "reads orders.total"},
		{"composite call before field", "SELECT customer_id(o) FROM orders o", "calls customer_id_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"schema-qualified call", "SELECT public.customer_id(o) FROM orders o", "calls customer_id_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"dot field before method", "SELECT o.customer_id FROM orders o", "reads orders.customer_id"},
		{"dot method", "SELECT o.method FROM orders o", "calls method_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"record method", "SELECT o.method_record FROM orders o", "calls method_record|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"nonarray method", "SELECT (c.id).method_nonarray FROM customers c", "calls method_nonarray|reads customers.id"},
		{"compatible method", "SELECT o.method_compatible FROM orders o", "calls method_compatible|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"domain exact method", "SELECT domain_method(c.name) FROM customers c", "calls domain_exact|reads customers.name"},
		{"domain base method", "SELECT method(c.name) FROM customers c", "calls method_row|reads customers.name"},
		{"ambiguous composite method", "SELECT o.ambiguous_method FROM orders o", "reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"parenthesized dot method", "SELECT (o).method FROM orders o", "calls method_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"dot method with defaults", "SELECT o.default_method FROM orders o", "calls default_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"function call with defaults before field", "SELECT default_method(o) FROM orders o(k, default_method, cid, label)", "calls default_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"polymorphic dot method", "SELECT o.poly FROM orders o", "calls poly_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"polymorphic function call", "SELECT poly(o) FROM orders o", "calls poly_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"composite column field", "SELECT total(c.id) FROM customers c", "reads customers.id|reads orders.total"},
		{"composite column method", "SELECT (c.id).method FROM customers c", "calls method_row|reads customers.id"},
		{"positional composite projection", "SELECT total($1)", "reads orders.total"},
		{"named composite projection", "SELECT total(arg)", "reads orders.total"},
		{"scalar subquery composite projection", "SELECT total((SELECT c.id FROM customers c LIMIT 1))", "reads customers.id|reads orders.total"},
		{"cast row composite projection", `SELECT total(ROW(1,2,3,'')::orders)`, "reads orders.total"},
		{"coalesce composite projection", "SELECT total(COALESCE(c.id,a.id)) FROM customers c CROSS JOIN audit a", "reads audit.id|reads customers.id|reads orders.total"},
		{"greatest composite projection", "SELECT (GREATEST(c.id,a.id)).total FROM customers c CROSS JOIN audit a", "reads audit.id|reads customers.id|reads orders.total"},
		{"nullif composite projection", "SELECT (NULLIF(c.id,a.id)).total FROM customers c CROSS JOIN audit a", "reads audit.id|reads customers.id|reads orders.total"},
		{"case composite projection", "SELECT total(CASE WHEN c.name IS NULL THEN c.id ELSE a.id END) FROM customers c CROSS JOIN audit a", "reads audit.id|reads customers.id|reads customers.name|reads orders.total"},
		{"case implicit null composite projection", "SELECT total(CASE WHEN true THEN c.id END) FROM customers c", "reads customers.id|reads orders.total"},
		{"array composite projection", "SELECT total((ARRAY[c.id, c.id])[1]) FROM customers c", "reads customers.id|reads orders.total"},
		{"array subquery composite projection", "SELECT total((ARRAY(SELECT c.id FROM customers c))[1])", "reads customers.id|reads orders.total"},
		{"array cast composite projection", "SELECT total((NULL::orders[])[1])", "reads orders.total"},
		{"PL typed parameter projection", "BEGIN RETURN total(arg); END", "reads orders.total"},
		{"PL shadowing", "BEGIN DECLARE arg text := 'hello'; BEGIN PERFORM total(arg); END; RETURN total(arg); END", "calls total_text|reads orders.total"},
		{"nested method result", "SELECT (o.next_row).total FROM orders o", "calls next_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"method result projection", "SELECT total((c.id).next_row) FROM customers c", "calls next_row|reads customers.id|reads orders.total"},
		{"routine result projection", "SELECT (next_row(c.id)).total FROM customers c", "calls next_row|reads customers.id|reads orders.total"},
		{"derived row call before field", "SELECT row_label(q) FROM (SELECT id,total AS row_label FROM orders) q", "calls row_label_poly|reads orders.id|reads orders.total"},
		{"derived row dot method", "SELECT q.row_label FROM (SELECT id,total FROM orders) q", "calls row_label_poly|reads orders.id|reads orders.total"},
		{"cte row call before field", "WITH q(k,row_label) AS (SELECT id,total FROM orders) SELECT row_label(q) FROM q", "calls row_label_poly|reads orders.id|reads orders.total"},
		{"cte row dot field precedence", "WITH q(k, amount) AS (SELECT id,total FROM orders) SELECT q.row_label FROM q AS q(k, row_label)", "reads orders.id|reads orders.total"},
		{"derived record overload", "SELECT dispatch(q.*) FROM (SELECT id,total FROM orders) q", "calls record_dispatch|reads orders.id|reads orders.total"},
		{"derived row cast candidate", "SELECT q.customer_id FROM (SELECT * FROM orders) q(k, amount, renamed, label)", "calls customer_id_row|reads orders.Display Name|reads orders.customer_id|reads orders.id|reads orders.total"},
		{"derived record column field type", "SELECT pick((v.rec).renamed) FROM (SELECT q AS rec FROM (SELECT name AS renamed FROM customers) q) v", "calls pick_domain|reads customers.name"},
		{"derived record column field projection", "SELECT pick(renamed(v.rec)) FROM (SELECT q AS rec FROM (SELECT name AS renamed FROM customers) q) v", "calls pick_domain|reads customers.name"},
		{"derived alias shadowed by column", "SELECT pick(q) FROM (SELECT name AS q FROM customers) q", "calls pick_domain|reads customers.name"},
		{"polymorphic domain overload", "SELECT pick(echo_arg(c.name)) FROM customers c", "calls echo|calls pick_domain|reads customers.name"},
		{"polymorphic result field", "SELECT (echo_arg(c.id)).total FROM customers c", "calls echo|reads customers.id|reads orders.total"},
		{"polymorphic dot method result field", "SELECT (c.id).echo_arg.total FROM customers c", "calls echo|reads customers.id|reads orders.total"},
		{"polymorphic matching inputs", "SELECT (echo_pair(c.id,c.id)).total FROM customers c", "calls echo_pair|reads customers.id|reads orders.total"},
		{"inner join composite key", "SELECT (id).total FROM customers JOIN audit USING (id)", "reads audit.id|reads customers.id|reads orders.total"},
		{"full join composite key", "SELECT (id).total FROM customers FULL JOIN audit USING (id)", "reads audit.id|reads customers.id|reads orders.total"},
		{"recursive composite result", "WITH RECURSIVE q(r,n) AS (SELECT id,1 FROM customers UNION ALL SELECT r,n+1 FROM q WHERE n<2) SELECT (r).total FROM q", "reads customers.id|reads orders.total"},
		{"system qualified", "SELECT orders.ctid, public.orders.tableoid FROM orders", "reads orders"},
		{"system unqualified", "SELECT ctid FROM orders", "reads orders"},
		{"system local precedence", "SELECT (SELECT ctid FROM orders LIMIT 1) FROM customers c(ctid, name)", "reads customers|reads orders"},
		{"alias overrides system attribute", "SELECT ctid FROM customers c(ctid, name)", "reads customers.id"},
		{"system qualified through join", "SELECT o.ctid FROM orders o JOIN (SELECT 1) q ON true", "reads orders"},
		{"system absent on derived row", "SELECT (SELECT ctid FROM (SELECT 1) q LIMIT 1) FROM customers c(ctid, name)", "reads customers.id"},
		{"IN output label", `SELECT (SELECT "?column?" FROM (SELECT 2 IN (SELECT 2)) q) FROM customers c("?column?", name)`, "reads customers"},
		{"ANY output label", `SELECT (SELECT "?column?" FROM (SELECT 2=ANY(SELECT 2)) q) FROM customers c("?column?", name)`, "reads customers"},
		{"ALL output label", `SELECT q."?column?" FROM (SELECT 2=ALL(SELECT 2)) q`, ""},
		{"quantified expression weak label", `SELECT q.bool FROM (SELECT (2=ALL(SELECT 2))::boolean) q`, ""},
		{"anonymous parameter label", `SELECT (SELECT "?column?" FROM (SELECT $1) q) FROM customers c("?column?", name)`, "reads customers"},
		{"qualified anonymous parameter label", `SELECT q."?column?" FROM (SELECT $1) q`, ""},
		{"cast parameter label", `SELECT (SELECT int4 FROM (SELECT $1::integer) q) FROM customers c(int4, name)`, "reads customers"},
		{"case parameter label", `SELECT (SELECT "case" FROM (SELECT CASE WHEN true THEN $1 ELSE $1 END) q) FROM customers c("case", name)`, "reads customers"},
		{"case weak cast parameter label", `SELECT q."case" FROM (SELECT CASE WHEN true THEN $1 ELSE $1::integer END) q`, ""},
		{"cast case parameter label", `SELECT q.int4 FROM (SELECT (CASE WHEN true THEN $1 END)::integer) q`, ""},
		{"case named parameter label", `SELECT q.arg FROM (SELECT CASE WHEN true THEN arg ELSE arg END) q`, ""},
		{"named parameter label", `SELECT q.arg FROM (SELECT arg) q`, ""},
		{"explicit parameter label", `SELECT q.param FROM (SELECT $1 AS param) q`, ""},
	}
	for _, tc := range cases {
		routine := snapshot.Routine{ID: tc.name, Language: "sql", Schema: "public", Body: tc.sql, Definition: tc.sql, SearchPath: []string{"public"}}
		if strings.Contains(tc.name, "parameter") || tc.name == "PL shadowing" || tc.name == "named composite projection" || tc.name == "positional composite projection" {
			routine.Args = "arg orders"
			routine.ArgTypes = []string{"10000"}
			routine.Definition = "CREATE FUNCTION f(arg orders) RETURNS int LANGUAGE sql AS $$" + tc.sql + "$$"
			if strings.Contains(tc.name, "label") {
				routine.Args = "arg integer"
				routine.ArgTypes = []string{"23"}
				routine.Definition = strings.Replace(routine.Definition, "arg orders", "arg integer", 1)
			}
			if strings.HasPrefix(tc.name, "PL ") {
				routine.Language = "plpgsql"
				routine.Definition = strings.Replace(routine.Definition, "LANGUAGE sql", "LANGUAGE plpgsql", 1)
			}
		}
		routines = append(routines, routine)
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var got []string
			for _, e := range s.Relationships {
				if e.Source == tc.name {
					got = append(got, e.Kind+" "+e.Target)
				}
			}
			slices.Sort(got)
			if strings.Join(got, "|") != tc.want {
				t.Errorf("relationships %v, want %q", got, tc.want)
			}
			ambiguous := false
			for _, d := range s.Diagnostics.Unresolved {
				if d.OwnerID == tc.name {
					ambiguous = tc.name == "ambiguous composite method" && d.Reason == "ambiguous" &&
						slices.Equal(d.CandidateIDs, []string{"ambiguous_cast", "ambiguous_element", "ambiguous_record"})
					if !ambiguous {
						t.Errorf("unexpected diagnostic: %+v", d)
					}
				}
			}
			if tc.name == "ambiguous composite method" && !ambiguous {
				t.Error("missing ambiguity diagnostic")
			}
		})
	}
}

func TestNativeScopeOutputLineage(t *testing.T) {
	cases := []struct{ name, query, want string }{
		{"json array named window", "SELECT json_arrayagg(total) OVER w FROM orders WINDOW w AS (ORDER BY id)", "orders.id orders.total"},
		{"json object inherited window", "SELECT json_objectagg('key' VALUE total) OVER (w ORDER BY id) FROM orders WINDOW w AS (PARTITION BY customer_id)", "orders.customer_id orders.id orders.total"},
		{"array sublink sort", "SELECT ARRAY(SELECT total FROM orders ORDER BY id)", "orders.id orders.total"},
		{"array sublink alias precedence", "SELECT ARRAY(SELECT total AS id FROM orders ORDER BY id)", "orders.total"},
		{"array sublink ordinal", "SELECT ARRAY(SELECT total FROM orders ORDER BY 1)", "orders.total"},
		{"ordinary select sort", "SELECT total FROM orders ORDER BY id", "orders.total"},
		{"derived record column field", "SELECT (v.rec).renamed FROM (SELECT q AS rec FROM (SELECT id,total AS renamed FROM orders) q) v", "orders.total"},
		{"derived record column projection", "SELECT renamed(v.rec) FROM (SELECT q AS rec FROM (SELECT id,total AS renamed FROM orders) q) v", "orders.total"},
		{"exists scalar expression", "SELECT EXISTS(SELECT total+1 FROM orders)", ""},
		{"exists scalar cast", "SELECT EXISTS(SELECT total::bigint FROM orders)", ""},
		{"exists real field with set-returning namesake", "SELECT EXISTS(SELECT o.id FROM orders o)", ""},
		{"exists aliased field with set-returning namesake", "SELECT EXISTS(SELECT o.id FROM orders o(k,id))", ""},
		{"exists composite field with set-returning namesake", "SELECT EXISTS(SELECT (customers.id).id FROM customers)", ""},
		{"exists set-returning method", "SELECT EXISTS(SELECT o.set_method FROM orders o)", "orders.Display Name orders.customer_id orders.id orders.total"},
		{"exists nested set-returning method", "SELECT EXISTS(SELECT abs((customers.id).set_method) FROM customers)", "customers.id"},
		{"exists scalar window", "SELECT EXISTS(SELECT row_number() OVER (ORDER BY total) FROM orders)", ""},
		{"exists scalar aggregate window", "SELECT EXISTS(SELECT max(total) OVER () FROM orders)", ""},
		{"exists scalar JSON window", "SELECT EXISTS(SELECT json_arrayagg(total) OVER () FROM orders)", ""},
		{"exists grouped scalar", "SELECT EXISTS(SELECT total FROM orders GROUP BY total)", ""},
		{"exists grouping offset", "SELECT EXISTS(SELECT 1 FROM orders GROUP BY total OFFSET 1)", "orders.total"},
		{"exists grouping ordinal offset", "SELECT EXISTS(SELECT total FROM orders GROUP BY 1 OFFSET 1)", "orders.total"},
		{"exists grouping sets offset", "SELECT EXISTS(SELECT 1 FROM orders GROUP BY GROUPING SETS ((id, total), ()) OFFSET 1)", "orders.id orders.total"},
		{"exists grouping alias offset", "SELECT EXISTS(SELECT total AS key FROM orders GROUP BY key OFFSET 1)", "orders.total"},
		{"exists grouping with having", "SELECT EXISTS(SELECT 1 FROM orders GROUP BY total HAVING count(*) > 1)", "orders.total"},
		{"exists offset input", "SELECT EXISTS(SELECT 1 FROM orders OFFSET customers.id) FROM customers", "customers.id"},
		{"exists srfs", "SELECT EXISTS(SELECT generate_series(1, total) FROM orders)", "orders.total"},
		{"exists sibling", "SELECT EXISTS(SELECT generate_series(1, total), id FROM orders)", "orders.total"},
		{"exists scalar function", "SELECT EXISTS(SELECT abs(total) FROM orders)", ""},
		{"exists scalar function sibling", "SELECT EXISTS(SELECT generate_series(1, total), abs(id) FROM orders)", "orders.total"},
		{"exists srf inside scalar function", "SELECT EXISTS(SELECT abs(generate_series(1, total)) FROM orders)", "orders.total"},
		{"exists except", "SELECT EXISTS(SELECT total FROM orders EXCEPT SELECT id FROM orders)", "orders.id orders.total"},
		{"exists srf operator", "SELECT EXISTS(SELECT total OPERATOR(public.#) 1 FROM orders)", "orders.total"},
		{"exists aggregate", "SELECT EXISTS(SELECT max(total) FROM orders)", ""},
		{"exists set operation", "SELECT EXISTS(SELECT total FROM orders INTERSECT SELECT id FROM orders)", "orders.id orders.total"},
		{"exists union all scalar", "SELECT EXISTS(SELECT total FROM orders UNION ALL SELECT id FROM orders)", ""},
		{"exists union values projection", "SELECT EXISTS(SELECT 1 UNION ALL VALUES (orders.total)) FROM orders", ""},
		{"exists union distinct scalar", "SELECT EXISTS(SELECT total FROM orders UNION SELECT id FROM orders)", ""},
		{"exists union distinct with offset", "SELECT EXISTS(SELECT total FROM orders UNION SELECT id FROM orders OFFSET 1)", "orders.id orders.total"},
		{"exists union all with offset", "SELECT EXISTS(SELECT total FROM orders UNION ALL SELECT id FROM orders OFFSET 1)", ""},
		{"exists nested union distinct with outer offset", "SELECT EXISTS((SELECT total FROM orders UNION SELECT id FROM orders) UNION ALL SELECT customer_id FROM orders OFFSET 1)", "orders.id orders.total"},
		{"exists union srf", "SELECT EXISTS(SELECT generate_series(1,total) FROM orders UNION ALL SELECT id FROM orders)", "orders.total"},
		{"exists distinct scalar", "SELECT EXISTS(SELECT DISTINCT total FROM orders)", ""},
		{"exists distinct with offset", "SELECT EXISTS(SELECT DISTINCT total FROM orders OFFSET 1)", "orders.total"},
		{"exists distinct with zero offset", "SELECT EXISTS(SELECT DISTINCT total FROM orders OFFSET 0)", ""},
		{"exists distinct on with offset", "SELECT EXISTS(SELECT DISTINCT ON (id) total FROM orders OFFSET 1)", "orders.id"},
		{"exists SQL JSON object", "SELECT EXISTS(SELECT json_object('a': total) FROM orders)", ""},
		{"exists SQL JSON array", "SELECT EXISTS(SELECT json_array(total, id) FROM orders)", ""},
		{"exists SQL JSON value", `SELECT EXISTS(SELECT json_value(total::text::jsonb, '$') FROM orders)`, ""},
		{"exists SQL JSON serialize", "SELECT EXISTS(SELECT json_serialize(total::text::json) FROM orders)", ""},
		{"exists field indirection", "SELECT EXISTS(SELECT (ROW(total,id)).f1 FROM orders)", ""},
		{"exists array with SRF indirection", "SELECT EXISTS(SELECT (ARRAY[generate_series(1,total)])[id] FROM orders)", "orders.id orders.total"},
	}
	s := scopeCatalog()
	s.SetReturningOps = map[string]bool{"#": true}
	s.ScalarBuiltinFunctions = map[string]bool{"abs": true}
	s.TypeShapes = map[string]snapshot.TypeShape{"10000": {Relation: "orders"}}
	s.RelationTypes = map[string]string{"orders": "10000"}
	s.ColumnTypes = map[string]string{"customers.id": "10000"}
	s.CatalogOverloads = []snapshot.Routine{
		{ID: "builtin_max", Name: "max", Kind: "function", Schema: "pg_catalog", Aggregate: true,
			CallParameters: []snapshot.CallParameter{{Mode: "i"}}},
	}
	for _, name := range []string{"id", "set_method"} {
		arg := "10000"
		s.CatalogOverloads = append(s.CatalogOverloads, snapshot.Routine{ID: name, Name: name, Kind: "function", Schema: "public", InputTypes: &arg, SetReturning: true, CallParameters: []snapshot.CallParameter{{Mode: "i"}}})
	}
	for _, tc := range cases {
		s.Objects = append(s.Objects, snapshot.Object{ID: tc.name, Name: tc.name, Kind: "view", Schema: "public"})
		s.Columns = append(s.Columns, snapshot.Column{ID: tc.name + ".out", ObjectID: tc.name, Name: "out", Position: 1})
		s.Definitions = append(s.Definitions, snapshot.Definition{OwnerID: tc.name, SQL: tc.query})
		for _, ref := range []string{"orders.id", "orders.total", "orders.customer_id", "orders.Display Name", "customers.id"} {
			s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "selects|" + tc.name + "|" + ref, Source: tc.name, Target: ref, Kind: "selects", Provenance: "catalog"})
		}
	}
	if err := Analyze(t.Context(), s, nil); err != nil {
		t.Fatal(err)
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var got []string
			for _, e := range s.Relationships {
				if e.Source == tc.name+".out" {
					got = append(got, e.Target)
				}
			}
			slices.Sort(got)
			if strings.Join(got, " ") != tc.want {
				t.Errorf("lineage %v, want %q", got, tc.want)
			}
		})
	}
}
