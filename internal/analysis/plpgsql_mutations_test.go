package analysis

import (
	"slices"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestTriggerDatumWrites(t *testing.T) {
	for _, tc := range []struct {
		name, body string
		want       []string
	}{
		{
			"field targets", `DECLARE local_value integer;
BEGIN
  SELECT NEW.id + 1, 0 INTO NEW.total, local_value;
  NEW.customer_id := NEW.id;
  GET DIAGNOSTICS local_value = ROW_COUNT, NEW.id = ROW_COUNT;
  DECLARE NEW record;
  BEGIN
    SELECT 1 AS "Display Name", 'local' AS name INTO NEW;
    SELECT 2 INTO NEW."Display Name";
    GET DIAGNOSTICS NEW.name = ROW_COUNT;
  END;
  RETURN NEW;
END`,
			[]string{"customers.id fallback", "orders.customer_id fallback", "orders.id fallback", "orders.total fallback"},
		},
		{
			"whole row", `BEGIN
  NEW := OLD;
  RETURN NEW;
END`,
			[]string{"customers.id fallback", "customers.name fallback", "orders.Display Name fallback", "orders.customer_id fallback", "orders.id fallback", "orders.total fallback"},
		},
		{
			"dynamic cursor and foreach targets", `DECLARE
  local_value integer;
  c CURSOR FOR SELECT 43, 0;
BEGIN
  EXECUTE 'SELECT 1';
  EXECUTE 'SELECT 42, 0' INTO NEW.total, local_value;
  OPEN c;
  FETCH c INTO NEW.customer_id, local_value;
  CLOSE c;
  FOREACH NEW."Display Name" IN ARRAY ARRAY['updated'] LOOP NULL; END LOOP;
  SELECT 44 INTO NEW.id;
  DECLARE NEW record;
  BEGIN
    EXECUTE 'SELECT 1 AS name' INTO NEW;
    EXECUTE 'SELECT 1' INTO NEW.name;
    OPEN c;
    FETCH c INTO NEW.name, local_value;
    CLOSE c;
    FOREACH NEW.name IN ARRAY ARRAY[2] LOOP NULL; END LOOP;
  END;
  RETURN NEW;
END`,
			[]string{"customers.id fallback", "orders.Display Name fallback", "orders.customer_id fallback", "orders.id fallback", "orders.total fallback"},
		},
		{
			"dynamic whole row", `BEGIN
  EXECUTE 'SELECT 42' INTO NEW;
  RETURN NEW;
END`,
			[]string{"customers.id fallback", "customers.name fallback", "orders.Display Name fallback", "orders.customer_id fallback", "orders.id fallback", "orders.total fallback"},
		},
		{
			"cursor whole row", `DECLARE c CURSOR FOR SELECT 42;
BEGIN
  OPEN c;
  FETCH c INTO NEW;
  CLOSE c;
  RETURN NEW;
END`,
			[]string{"customers.id fallback", "customers.name fallback", "orders.Display Name fallback", "orders.customer_id fallback", "orders.id fallback", "orders.total fallback"},
		},
	} {
		t.Run(tc.name, func(t *testing.T) {
			s := scopeCatalog()
			for _, relation := range []string{"orders", "customers"} {
				trig := relation + "_trigger"
				s.Objects = append(s.Objects, snapshot.Object{ID: trig, Kind: "trigger", ParentID: relation})
				s.Relationships = append(s.Relationships, snapshot.Relationship{ID: "executes|" + trig + "|f", Kind: "executes", Source: trig, Target: "f", Provenance: "catalog"})
			}
			r := snapshot.Routine{ID: "f", Name: "f", Schema: "public", Language: "plpgsql", Returns: "trigger", Body: tc.body,
				Definition: "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS $$" + tc.body + "$$"}
			if err := Analyze(t.Context(), s, []snapshot.Routine{r}); err != nil {
				t.Fatal(err)
			}
			var got []string
			for _, e := range s.Relationships {
				if e.Source == r.ID && e.Kind == "modifies" {
					got = append(got, e.Target+" "+e.Provenance)
				}
			}
			slices.Sort(got)
			if !slices.Equal(got, tc.want) {
				t.Errorf("writes = %v, want %v", got, tc.want)
			}
			if len(s.Diagnostics.Unresolved) != 0 || len(s.Diagnostics.Warnings) != 0 {
				t.Errorf("diagnostics: %+v", s.Diagnostics)
			}
		})
	}
}
