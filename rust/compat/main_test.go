package main

import (
	"bytes"
	"context"
	"encoding/json"
	"reflect"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestAnalysisMetadata(t *testing.T) {
	var snap snapshot.Snapshot
	metadata := `[
      ["column", {"id":"c1","typeOID":"23"}],
      ["rowtype_relation", {"schema":"s","name":"t","relation":"r1"}],
      ["routine", {"id":"f2","kind":"p","visible":true,"inputCount":2,"defaultCount":1,
       "argNames":["a","out","b"],"argModes":["i","o","i"]}],
      ["routine", {"id":"f1","kind":"f","inputCount":0}],
      ["type_shape", {"oid":"25","relation":"r1","composite":true}]
    ]`
	routines, err := readMetadata(json.NewDecoder(strings.NewReader(metadata)), &snap, 160016)
	if err != nil {
		t.Fatal(err)
	}
	if len(routines) != 2 || routines[0].ID != "f1" || routines[1].Kind != "procedure" ||
		routines[1].ServerVersion != 160016 || !snap.VisibleRoutines["f2"] ||
		snap.ColumnTypes["c1"] != "23" || snap.RowtypeRelations["t"]["s"] != "r1" ||
		snap.RelationTypes["r1"] != "25" || !snap.TypeShapes["25"].Composite || snap.CatalogOverloads == nil {
		t.Fatalf("incomplete analysis metadata: %#v", routines)
	}
	want := []snapshot.CallParameter{{Mode: "i", Name: "a"}, {Mode: "o", Name: "out"}, {Mode: "i", Name: "b", Defaulted: true}}
	if !reflect.DeepEqual(routines[1].CallParameters, want) {
		t.Fatalf("parameters: %#v", routines[1].CallParameters)
	}
}

func TestProtocol(t *testing.T) {
	s := snapshot.New("demo", nil, nil)
	var input, output bytes.Buffer
	if err := json.NewEncoder(&input).Encode([]any{s, 160016, []any{}}); err != nil {
		t.Fatal(err)
	}
	if err := run(context.Background(), &input, &output); err != nil {
		t.Fatal(err)
	}
	var result []json.RawMessage
	if err := json.Unmarshal(output.Bytes(), &result); err != nil || len(result) != 3 {
		t.Fatalf("result %s, %v", output.Bytes(), err)
	}
	for _, invalid := range []string{`[{},160016,[["unknown",{}]]]`, `[{},160016,[["column"]]]`, `[{},160016,[],true]`, `[{},160016,[]] null`} {
		if err := run(context.Background(), strings.NewReader(invalid), &bytes.Buffer{}); err == nil {
			t.Fatalf("accepted %s", invalid)
		}
	}
}

func TestCaptureProtocol(t *testing.T) {
	var out bytes.Buffer
	if err := runCapture(t.Context(), strings.NewReader(`[42, [], [], true]`), &out); err == nil {
		t.Fatal("accepted a non-string connection")
	}
	if err := runCapture(t.Context(), strings.NewReader(`["postgresql://test:secret@[", [], [], true]`), &out); err != nil {
		t.Fatal(err)
	}
	if got := strings.TrimSpace(out.String()); got != `[null,"cannot connect to PostgreSQL; check DATABASE_URL and server availability"]` {
		t.Fatalf("unexpected capture error: %s", got)
	}
}
