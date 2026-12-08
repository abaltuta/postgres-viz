// Command postgres-viz-analyzer supports compatibility capture and analysis
// for the Rust CLI and starts the isolated Go parser worker.
package main

import (
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/signal"
	"slices"
	"strings"
	"syscall"

	"postgres-viz/internal/analysis"
	"postgres-viz/internal/catalog"
	"postgres-viz/internal/snapshot"
)

func delimiter(d *json.Decoder, want json.Delim) error {
	token, err := d.Token()
	if err != nil {
		return err
	}
	if token != want {
		return fmt.Errorf("analysis protocol: expected %c", want)
	}
	return nil
}

func initMetadata(s *snapshot.Snapshot) {
	s.VisibleRelations = map[string]string{}
	s.SeriesOverloadViews = map[string][]snapshot.ViewOverload{}
	s.ScalarRangeShadows = map[string][]snapshot.ViewOverload{}
	s.PinnedSetFunctions = map[string]bool{}
	s.CatalogRelations = map[string]bool{}
	s.HiddenRelations = map[string]bool{}
	s.RowtypeRelations = map[string]map[string]string{}
	s.CatalogOverloads = []snapshot.Routine{}
	s.CallTypes = map[string]map[string]string{}
	s.VisibleCallTypes = map[string]string{}
	s.CallTypeInfo = map[string]snapshot.CallTypeInfo{}
	s.ExplicitCasts = map[[2]string]string{}
	s.VisibleRoutines = map[string]bool{}
	s.ColumnTypes = map[string]string{}
	s.RelationTypes = map[string]string{}
	s.TypeShapes = map[string]snapshot.TypeShape{}
	s.InheritedRowTypes = map[string][]string{}
	s.ImplicitRowCasts = map[string][]string{}
	s.SetReturningOps = map[string]bool{}
	s.ScalarBuiltinFunctions = map[string]bool{}
	s.ConstraintIndexSQL = map[string]string{}
}

type catalogRow struct {
	snapshot.Routine
	snapshot.TypeShape
	snapshot.CallTypeInfo
	InputCount, DefaultCount                                 int
	ArgNames, ArgModes                                       []string
	Visible                                                  bool
	OID, TypeOID, Source, Target, Method, Child, Parent, SQL string
}

func (r *catalogRow) parameters() ([]snapshot.CallParameter, error) {
	n := max(r.InputCount, len(r.ArgModes))
	if r.InputCount < 0 || r.InputCount > 32767 || (len(r.ArgModes) > 0 && len(r.ArgModes) < n) ||
		(len(r.ArgNames) > 0 && len(r.ArgNames) < n) {
		return nil, errors.New("invalid catalog routine arguments")
	}
	var seen int
	params := make([]snapshot.CallParameter, 0, r.InputCount)
	for i := range n {
		mode := "i"
		if len(r.ArgModes) != 0 {
			mode = r.ArgModes[i]
		}
		input := mode != "o" && mode != "t"
		if input {
			seen++
		} else if r.Kind != "p" {
			continue
		}
		p := snapshot.CallParameter{Mode: mode, Defaulted: input && seen > r.InputCount-r.DefaultCount, Variadic: mode == "v"}
		if len(r.ArgNames) > 0 {
			p.Name = r.ArgNames[i]
		}
		params = append(params, p)
	}
	return params, nil
}

func setSchemaValue(values map[string]map[string]string, name, schema, value string) {
	if values[name] == nil {
		values[name] = map[string]string{}
	}
	values[name][schema] = value
}

func readMetadata(d *json.Decoder, s *snapshot.Snapshot, version int) ([]snapshot.Routine, error) {
	initMetadata(s)
	flags := map[string]map[string]bool{
		"catalog_relation": s.CatalogRelations, "hidden_relation": s.HiddenRelations,
		"pinned_set_function": s.PinnedSetFunctions, "set_returning_operator": s.SetReturningOps,
		"scalar_builtin_function": s.ScalarBuiltinFunctions,
	}
	if err := delimiter(d, '['); err != nil {
		return nil, err
	}
	var routines []snapshot.Routine
	for d.More() {
		if err := delimiter(d, '['); err != nil {
			return nil, err
		}
		var category string
		if err := d.Decode(&category); err != nil {
			return nil, err
		}
		if flag := flags[category]; flag != nil {
			var name string
			if err := d.Decode(&name); err != nil {
				return nil, err
			}
			flag[name] = true
		} else {
			var r catalogRow
			if err := d.Decode(&r); err != nil {
				return nil, err
			}
			switch category {
			case "rowtype_relation":
				setSchemaValue(s.RowtypeRelations, r.Name, r.Schema, r.Relation)
			case "call_type":
				setSchemaValue(s.CallTypes, r.Name, r.Schema, r.OID)
				s.CallTypeInfo[r.OID] = r.CallTypeInfo
				if r.Visible {
					s.VisibleCallTypes[r.Name] = r.OID
				}
			case "explicit_cast":
				s.ExplicitCasts[[2]string{r.Source, r.Target}] = r.Method
			case "visible_relation":
				s.VisibleRelations[r.Name] = r.ID
			case "series_overload_view", "scalar_range_shadow":
				overloads := s.SeriesOverloadViews
				if category == "scalar_range_shadow" {
					overloads = s.ScalarRangeShadows
				}
				params, err := r.parameters()
				if err != nil {
					return nil, err
				}
				overloads[r.ID] = append(overloads[r.ID], snapshot.ViewOverload{
					Name: r.Name, Schema: r.Schema, Visible: r.Visible, Parameters: params,
				})
			case "type_shape":
				s.TypeShapes[r.OID] = r.TypeShape
				if r.Relation != "" {
					s.RelationTypes[r.Relation] = r.OID
				}
			case "inherited_row_type":
				s.InheritedRowTypes[r.Child] = append(s.InheritedRowTypes[r.Child], r.Parent)
			case "implicit_row_cast":
				s.ImplicitRowCasts[r.Source] = append(s.ImplicitRowCasts[r.Source], r.Target)
			case "column":
				s.ColumnTypes[r.ID] = r.TypeOID
			case "constraint_index":
				s.ConstraintIndexSQL[r.ID] = r.SQL
			case "routine", "catalog_overload":
				params, err := r.parameters()
				if err != nil {
					return nil, err
				}
				r.CallParameters = params
				if r.Visible {
					s.VisibleRoutines[r.ID] = true
				}
				if r.Kind == "p" {
					r.Kind = "procedure"
				} else {
					r.Kind = "function"
				}
				if category == "catalog_overload" {
					s.CatalogOverloads = append(s.CatalogOverloads, r.Routine)
				} else {
					r.ServerVersion = version
					routines = append(routines, r.Routine)
				}
			default:
				return nil, fmt.Errorf("unknown catalog metadata category %q", category)
			}
		}
		if err := delimiter(d, ']'); err != nil {
			return nil, err
		}
	}
	if err := delimiter(d, ']'); err != nil {
		return nil, err
	}
	slices.SortFunc(routines, func(a, b snapshot.Routine) int { return cmp.Compare(a.ID, b.ID) })
	return routines, nil
}

func run(ctx context.Context, in io.Reader, out io.Writer) error {
	d := json.NewDecoder(in)
	if err := delimiter(d, '['); err != nil {
		return err
	}
	var s snapshot.Snapshot
	var version int
	if err := d.Decode(&s); err != nil {
		return err
	}
	if err := d.Decode(&version); err != nil {
		return err
	}
	routines, err := readMetadata(d, &s, version)
	if err != nil {
		return err
	}
	if err := delimiter(d, ']'); err != nil {
		return err
	}
	if _, err := d.Token(); !errors.Is(err, io.EOF) {
		return errors.New("unexpected trailing analysis data")
	}
	if err := analysis.Analyze(ctx, &s, routines); err != nil {
		return err
	}
	return json.NewEncoder(out).Encode([3]any{s.Relationships, s.Evidence, s.Diagnostics})
}

func runCapture(ctx context.Context, in io.Reader, out io.Writer) error {
	decoder := json.NewDecoder(in)
	if err := delimiter(decoder, '['); err != nil {
		return err
	}
	var conn string
	var include, exclude []string
	var includeFK bool
	for _, field := range []any{&conn, &include, &exclude, &includeFK} {
		if err := decoder.Decode(field); err != nil {
			return err
		}
	}
	if err := delimiter(decoder, ']'); err != nil {
		return err
	}
	if _, err := decoder.Token(); !errors.Is(err, io.EOF) {
		return errors.New("unexpected trailing capture data")
	}
	if !strings.HasPrefix(conn, "postgresql://") && !strings.HasPrefix(conn, "postgres://") {
		return errors.New("expected a PostgreSQL connection URI")
	}
	s, routines, err := catalog.Capture(ctx, conn, include, exclude, includeFK)
	if err == nil {
		err = analysis.Analyze(ctx, s, routines)
	}
	encoder := json.NewEncoder(out)
	if err != nil {
		return encoder.Encode([2]any{nil, err.Error()})
	}
	s.CompleteEvidence()
	return encoder.Encode([2]any{s, nil})
}

func main() {
	var err error
	switch {
	case len(os.Args) == 2 && os.Args[1] == "__parser":
		err = analysis.Worker()
	case len(os.Args) == 2 && os.Args[1] == "__capture":
		ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
		err = runCapture(ctx, os.Stdin, os.Stdout)
		stop()
	case len(os.Args) == 1:
		ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
		err = run(ctx, os.Stdin, os.Stdout)
		stop()
	default:
		err = errors.New("unexpected analyzer arguments")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
