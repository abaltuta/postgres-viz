package analysis

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"slices"
	"strings"
	"testing"
	"time"

	"postgres-viz/internal/snapshot"
)

func TestMain(m *testing.M) {
	if len(os.Args) == 2 && os.Args[1] == "__parser" {
		if os.Getenv("PGVIZ_TEST_HUNG_PARSER") == "1" {
			var warmup request
			if err := json.NewDecoder(os.Stdin).Decode(&warmup); err != nil {
				os.Exit(1)
			}
			if err := json.NewEncoder(os.Stdout).Encode(response{Tree: json.RawMessage("{}")}); err != nil {
				os.Exit(1)
			}
			time.Sleep(time.Minute)
			return
		}
		if err := Worker(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	os.Exit(m.Run())
}

func TestWorkerTimeoutAndRecovery(t *testing.T) {
	t.Setenv("PGVIZ_TEST_HUNG_PARSER", "1")
	p := &parser{ctx: context.Background()}
	defer p.close()
	if _, err := p.run(request{ScanColumns: true, SQL: "SELECT 1"}); err == nil || !strings.Contains(err.Error(), "timed out") {
		t.Fatalf("expected timeout, got %v", err)
	}
	if p.cmd != nil {
		t.Fatal("timed-out worker still running")
	}
	t.Setenv("PGVIZ_TEST_HUNG_PARSER", "0")
	if _, err := p.parse("SELECT 2", false); err != nil {
		t.Fatal(err)
	}
	first := p.cmd.Process.Pid
	p.count = 500
	if _, err := p.parse("SELECT 3", false); err != nil {
		t.Fatal(err)
	}
	if first == p.cmd.Process.Pid {
		t.Fatal("parser process was not recycled")
	}
}

func TestWorkerColumnTokens(t *testing.T) {
	p := &parser{ctx: t.Context()}
	defer p.close()
	const sql = `x /* comment */ . "π"`
	dot, quote := strings.IndexByte(sql, '.'), strings.IndexByte(sql, '"')
	tree, err := p.run(request{ScanColumns: true, SQL: sql})
	if err != nil {
		t.Fatal(err)
	}
	bounds, ok := tree.([][2]int)
	if want := [][2]int{{0, 1}, {dot, dot + 1}, {quote, len(sql)}}; !ok || !slices.Equal(bounds, want) {
		t.Fatalf("got %T %v, want %v", tree, tree, want)
	}
	if _, err := p.run(request{ScanColumns: true, SQL: `'unterminated`}); err == nil {
		t.Fatal("scanner accepted an unterminated string")
	}
}

func TestWorkerRejectsInvalidColumnTokens(t *testing.T) {
	for _, response := range []string{`{"Tree":[[0,"x"]]}`, `{"Tree":[[0,2]]}`, `{"Tree":[[0]]}`} {
		p := &parser{ctx: t.Context(), enc: json.NewEncoder(io.Discard), dec: json.NewDecoder(strings.NewReader(response))}
		if _, err := p.exchange(request{ScanColumns: true, SQL: "x"}, time.Second); err == nil {
			t.Errorf("accepted invalid scanner response %s", response)
		}
	}
}

func TestWorkerResponseTreeAcrossRequests(t *testing.T) {
	large := strings.Repeat("x", maxReusableTreeSize)
	responses := strings.NewReader(`{"Tree":{"value":1}}` + "\n" +
		`{"Error":"parse error"}` + "\n" +
		`{}` + "\n" +
		`{"Tree":null}` + "\n" +
		`{"Tree":null}` + "\n" +
		`{"Tree":[[0,"invalid"]],"Error":"scan error"}` + "\n" +
		`{"Tree":[[0,1]]}` + "\n" +
		`{"Tree":"` + large + `"}`)
	p := &parser{ctx: t.Context(), enc: json.NewEncoder(io.Discard), dec: json.NewDecoder(responses)}
	parse := request{SQL: "x"}
	scan := request{SQL: "x", ScanColumns: true}
	first, err := p.exchange(parse, time.Second)
	if err != nil || obj(first)["value"] != float64(1) {
		t.Fatalf("first parse returned %v, %v", first, err)
	}
	if _, err := p.exchange(parse, time.Second); err == nil || err.Error() != "parse error" {
		t.Fatalf("parse error response returned %v", err)
	}
	if _, err := p.exchange(parse, time.Second); err == nil {
		t.Fatal("missing tree was accepted")
	}
	if got, err := p.exchange(parse, time.Second); err != nil || got != nil {
		t.Fatalf("null parse tree returned %v, %v", got, err)
	}
	got, err := p.exchange(scan, time.Second)
	if bounds, ok := got.([][2]int); err != nil || !ok || bounds != nil {
		t.Fatalf("null scan tree returned %v, %v", got, err)
	}
	if _, err := p.exchange(scan, time.Second); err == nil || err.Error() != "scan error" {
		t.Fatalf("scan error response returned %v", err)
	}
	got, err = p.exchange(scan, time.Second)
	if bounds, ok := got.([][2]int); err != nil || !ok || !slices.Equal(bounds, [][2]int{{0, 1}}) {
		t.Fatalf("scanner recovery returned %v, %v", got, err)
	}
	if got, err := p.exchange(parse, time.Second); err != nil || got != large {
		t.Fatalf("large parse tree was not returned intact: %v", err)
	}
	if cap(p.tree) > maxReusableTreeSize {
		t.Fatalf("worker retained a %d-byte tree buffer", cap(p.tree))
	}
	if obj(first)["value"] != float64(1) {
		t.Fatalf("subsequent requests changed first tree to %v", first)
	}
}

func TestColumnIndexOrdering(t *testing.T) {
	ordered := []snapshot.Column{{ID: "a1", ObjectID: "a", Position: 1}, {ID: "a2", ObjectID: "a", Position: 2}, {ID: "b1", ObjectID: "b", Position: 1}}
	for _, columns := range [][]snapshot.Column{ordered, {ordered[1], ordered[2], ordered[0]}} {
		original := slices.Clone(columns)
		c := index(&snapshot.Snapshot{Columns: columns}, nil)
		if !slices.Equal(c.cols["a"], ordered[:2]) || !slices.Equal(c.cols["b"], ordered[2:]) || c.parents["a1"] != "a" || c.parents["a2"] != "a" || c.parents["b1"] != "b" {
			t.Fatalf("column index mismatch: columns=%v parents=%v", c.cols, c.parents)
		}
		if columns[0] == ordered[0] && (&c.cols["a"][0] != &columns[0] || cap(c.cols["a"]) != len(c.cols["a"])) {
			t.Fatal("sorted columns did not reuse a capacity-limited slice")
		}
		if !slices.Equal(columns, original) {
			t.Fatal("column indexing changed input order")
		}
	}
}

func TestWorkerCancellation(t *testing.T) {
	t.Setenv("PGVIZ_TEST_HUNG_PARSER", "1")
	ctx, cancel := context.WithTimeout(context.Background(), 100*time.Millisecond)
	defer cancel()
	p := &parser{ctx: ctx}
	defer p.close()
	if _, err := p.parse("SELECT 1", false); err == nil {
		t.Fatal("cancelled worker returned success")
	}
	if p.cmd != nil {
		t.Fatal("cancelled worker is still running")
	}
}

func TestRoutineFixture(t *testing.T) {
	data, err := os.ReadFile("../../examples/routines/routines.pgviz.json")
	if err != nil {
		t.Fatal(err)
	}
	var s snapshot.Snapshot
	if err := json.Unmarshal(data, &s); err != nil {
		t.Fatal(err)
	}
	var routines []snapshot.Routine
	for _, obj := range s.Objects {
		if obj.Kind != "function" && obj.Kind != "procedure" {
			continue
		}
		name, args, _ := strings.Cut(obj.Name, "(")
		for _, def := range s.Definitions {
			if def.OwnerID != obj.ID {
				continue
			}
			language := strings.Fields(obj.Detail)[0]
			_, rest, ok := strings.Cut(def.SQL, "AS $")
			if !ok {
				t.Fatal(def.SQL)
			}
			tag, body, _ := strings.Cut(rest, "$")
			body, _, _ = strings.Cut(body, "$"+tag+"$")
			routines = append(routines, snapshot.Routine{ID: obj.ID, Schema: obj.Schema, Name: name, Args: strings.TrimSuffix(args, ")"), Body: body, Definition: def.SQL, Language: language})
		}
	}
	edgeIDs := func(s snapshot.Snapshot) []string {
		var ids []string
		for _, e := range s.Relationships {
			ids = append(ids, e.ID+" "+e.Provenance)
		}
		slices.Sort(ids)
		return ids
	}
	want := edgeIDs(s)
	s.Relationships = slices.DeleteFunc(s.Relationships, func(e snapshot.Relationship) bool { return e.Provenance != "catalog" })
	s.Evidence = nil
	s.Diagnostics.Unresolved = nil
	if err := Analyze(context.Background(), &s, routines); err != nil {
		t.Fatal(err)
	}
	if got := edgeIDs(s); !slices.Equal(got, want) {
		t.Fatalf("relationships\ngot  %v\nwant %v", got, want)
	}
	if len(s.Diagnostics.Unresolved) != 1 || s.Diagnostics.Unresolved[0].Identifier != "EXECUTE" {
		t.Fatalf("diagnostics: %+v", s.Diagnostics.Unresolved)
	}
	for _, ref := range []string{"e.owner", "t.account_key", "t.change", "pending.delta"} {
		found := false
		for _, e := range s.Evidence {
			for _, d := range s.Definitions {
				if d.OwnerID == e.OwnerID && e.Start != nil && e.End != nil && d.SQL[*e.Start:*e.End] == ref {
					found = true
				}
			}
		}
		if found != (ref != "pending.delta") {
			t.Fatalf("incorrect attribution for %s", ref)
		}
	}
}
