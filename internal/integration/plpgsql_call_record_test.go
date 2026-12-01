package integration

import (
	"slices"
	"strings"
	"testing"

	"github.com/jackc/pgx/v5"
	"postgres-viz/internal/snapshot"
)

func exercisePLCallsAndDefaults(t *testing.T, db *pgx.Conn, scan func(...string) string, read func(string) *snapshot.Snapshot) {
	t.Helper()
	if _, err := db.Exec(t.Context(), `CREATE SCHEMA pl_call_record;
CREATE TABLE pl_call_record.target(input_value int, out_value int, inout_value int, untouched int);
CREATE TABLE pl_call_record.copied(payload int);
CREATE PROCEDURE pl_call_record.assign_values(IN incoming int, OUT outgoing int, INOUT accum int)
LANGUAGE plpgsql AS $$BEGIN outgoing := incoming + 700; accum := accum + incoming; END$$;
CREATE FUNCTION pl_call_record.apply_call() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  DECLARE NEW pl_call_record.target := ROW(0,0,0,10)::pl_call_record.target;
  BEGIN
    CALL pl_call_record.assign_values(2, NEW.out_value, NEW.untouched);
  END;
  CALL pl_call_record.assign_values(accum => NEW.inout_value, incoming => NEW.input_value, outgoing => NEW.out_value);
  RETURN NEW;
END$$;
CREATE TRIGGER call_trigger BEFORE INSERT ON pl_call_record.target
FOR EACH ROW EXECUTE FUNCTION pl_call_record.apply_call();
CREATE FUNCTION pl_call_record.seed() RETURNS pl_call_record.copied
LANGUAGE sql AS $$SELECT ROW(42)::pl_call_record.copied$$;
CREATE FUNCTION pl_call_record.read_defaults() RETURNS int LANGUAGE plpgsql AS $$
DECLARE value_from_call record DEFAULT pl_call_record.seed();
        value_from_select record = (SELECT c FROM pl_call_record.copied c);
BEGIN RETURN value_from_call.payload + value_from_select.payload; END$$;
CREATE FUNCTION pl_call_record.return_copy() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE copied record := NEW;
BEGIN copied.payload := 777; RETURN copied; END$$;
CREATE TRIGGER record_trigger BEFORE INSERT ON pl_call_record.copied
FOR EACH ROW EXECUTE FUNCTION pl_call_record.return_copy();
CREATE FUNCTION pl_call_record.call_span() RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  -- SELECT pl_call_record.seed()
  PERFORM pl_call_record.seed() /* trailing */;
END$$;`); err != nil {
		t.Fatal(err)
	}
	var input, output, accum, untouched int
	if err := db.QueryRow(t.Context(), "INSERT INTO pl_call_record.target VALUES (7,1,3,5) RETURNING *").Scan(&input, &output, &accum, &untouched); err != nil || input != 7 || output != 707 || accum != 10 || untouched != 5 {
		t.Fatalf("procedure trigger stored (%d, %d, %d, %d), error %v", input, output, accum, untouched, err)
	}
	var value int
	if err := db.QueryRow(t.Context(), "INSERT INTO pl_call_record.copied VALUES (100) RETURNING payload").Scan(&value); err != nil || value != 777 {
		t.Fatalf("record trigger stored %d, want 777, error %v", value, err)
	}
	if err := db.QueryRow(t.Context(), "SELECT pl_call_record.read_defaults()").Scan(&value); err != nil || value != 819 {
		t.Fatalf("record defaults returned %d, want 819, error %v", value, err)
	}
	if _, err := db.Exec(t.Context(), "SELECT pl_call_record.call_span()"); err != nil {
		t.Fatal(err)
	}

	s := read(scan("--schema", "pl_call_record"))
	objects, columns := map[string]string{}, map[string]string{}
	for _, o := range s.Objects {
		objects[o.ID], _, _ = strings.Cut(o.Name, "(")
	}
	for _, c := range s.Columns {
		columns[c.ID] = objects[c.ObjectID] + "." + c.Name
	}
	want := map[string][]string{
		"apply_call":    {"calls assign_values parsed", "modifies target.inout_value fallback", "modifies target.out_value fallback", "reads target.inout_value parsed", "reads target.input_value parsed", "reads target.untouched parsed"},
		"read_defaults": {"calls seed parsed", "reads copied.payload parsed"},
		"return_copy":   {"modifies copied.payload fallback", "reads copied.payload parsed"},
		"call_span":     {"calls seed parsed"},
	}
	var spanEdge string
	got := map[string][]string{}
	for _, edge := range s.Relationships {
		source := objects[edge.Source]
		if _, ok := want[source]; !ok {
			continue
		}
		target := columns[edge.Target]
		if edge.Kind == "calls" {
			target = objects[edge.Target]
			if source == "call_span" {
				spanEdge = edge.ID
			}
		}
		if target != "" {
			got[source] = append(got[source], edge.Kind+" "+target+" "+edge.Provenance)
		}
	}
	for source, edges := range want {
		slices.Sort(got[source])
		if !slices.Equal(got[source], edges) {
			t.Errorf("%s relationships = %v, want %v", source, got[source], edges)
		}
	}
	var def string
	for _, d := range s.Definitions {
		if objects[d.OwnerID] == "call_span" {
			def = d.SQL
		}
	}
	start := strings.Index(def, "PERFORM pl_call_record.seed()")
	if start < 0 {
		t.Fatal("snapshot missing executable call source")
	}
	start += len("PERFORM ")
	end := start + len("pl_call_record.seed")
	var found bool
	for _, e := range s.Evidence {
		if e.RelationshipID == spanEdge && e.Start != nil && e.End != nil && *e.Start == start && *e.End == end {
			found = true
		}
	}
	if !found {
		t.Errorf("call_span lacks evidence for the executable call at %d-%d", start, end)
	}
}
