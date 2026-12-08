package analysis

import (
	"slices"
	"strings"
	"testing"

	"postgres-viz/internal/snapshot"
)

func TestFunctionStyleCastCallSites(t *testing.T) {
	const sql = `SELECT item('value'), item(0), item(0::bigint), item('0'::varchar), item(NULL)`
	s := snapshot.New("test", nil, nil)
	s.Objects = append(s.Objects, snapshot.Object{ID: "f", Schema: "public", Kind: "function"})
	s.CallTypes = map[string]map[string]string{
		"item":    {"public": "item"},
		"int8":    {"pg_catalog": "20"},
		"varchar": {"pg_catalog": "1043"},
	}
	s.CallTypeInfo = map[string]snapshot.CallTypeInfo{
		"item": {CastTarget: true},
		"1043": {StringType: true},
	}
	s.TypeShapes = map[string]snapshot.TypeShape{"item": {Base: "20"}}
	s.ExplicitCasts = map[[2]string]string{{"23", "20"}: "f"}
	bigint := "20"
	routines := []snapshot.Routine{
		{ID: "caller", Schema: "public", Language: "sql", Body: sql, Definition: sql, SearchPath: []string{"public"}},
		{ID: "f", Schema: "public", Name: "item", InputTypes: &bigint, CallParameters: []snapshot.CallParameter{{}}},
	}
	if err := Analyze(t.Context(), s, routines); err != nil {
		t.Fatal(err)
	}
	var starts []int
	for _, e := range s.Evidence {
		if e.RelationshipID == "calls|caller|f" && e.Start != nil {
			starts = append(starts, *e.Start)
		}
	}
	want := []int{strings.Index(sql, "item(0)"), strings.Index(sql, "item(0::bigint)")}
	if !slices.Equal(starts, want) {
		t.Errorf("call locations = %v, want %v", starts, want)
	}
}
