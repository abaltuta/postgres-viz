package catalog

import (
	"bytes"
	"cmp"
	"context"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"strings"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgtype"
	"postgres-viz/internal/snapshot"
)

//go:embed catalog.sql
var catalogSQL string

func catalogQuery(version int) string {
	sqlBody := "NULL::pg_node_tree"
	if version >= 140000 {
		sqlBody = "p.prosqlbody"
	}
	searchPathSpace := ""
	if version >= 170000 {
		searchPathSpace = `\013` // Vertical tab became scanner whitespace in PostgreSQL 17.
	}
	return strings.NewReplacer("/*SQL_BODY*/", sqlBody, "/*SEARCH_PATH_EXTRA_SPACE*/", searchPathSpace).Replace(catalogSQL)
}

func schemaNames(names []string) []string {
	seen := make(map[string]bool, len(names))
	var result []string
	for _, name := range names {
		if name != "" && !seen[name] {
			result = append(result, name)
			seen[name] = true
		}
	}
	return result
}

// pgx's connection and configuration errors may contain the original DSN.
func stageError(ctx context.Context, stage string, err error) error {
	if ctx.Err() != nil {
		return ctx.Err()
	}
	var pgErr *pgconn.PgError
	if errors.As(err, &pgErr) {
		return fmt.Errorf("%s: PostgreSQL error %s (%s)", stage, pgErr.Code, pgErr.Severity)
	}
	return errors.New(stage)
}

const maxBufferedCatalogRow = 16 << 10

type catalogRowDecoder struct {
	reader  bytes.Reader
	decoder *json.Decoder
}

func (d *catalogRowDecoder) decode(data []byte, target any) error {
	// Large definitions can be decoded directly without growing the reusable buffer.
	if len(data) > maxBufferedCatalogRow {
		return json.Unmarshal(data, target)
	}
	if d.decoder == nil {
		d.decoder = json.NewDecoder(&d.reader)
	}
	// PostgreSQL returns one JSON value per row. Only reuse the decoder
	// when it consumed the whole row so buffered bytes cannot reach the next one.
	offset := d.decoder.InputOffset()
	d.reader.Reset(data)
	err := d.decoder.Decode(target)
	d.reader.Reset(nil)
	if err != nil || d.decoder.InputOffset()-offset != int64(len(data)) {
		d.decoder = nil
		return json.Unmarshal(data, target)
	}
	return nil
}

const (
	captureBlockSize      = 512
	maxCaptureReserveRows = 1 << 20
)

type captureRows[T any] struct {
	full     [][]T
	current  []T
	reserved bool
}

func (r *captureRows[T]) reserve(count int64) bool {
	// Bound eager allocation. Larger captures can still grow as rows arrive.
	if count <= 0 || count > maxCaptureReserveRows || r.reserved || len(r.current) != 0 || len(r.full) != 0 {
		return false
	}
	r.current = make([]T, 0, int(count))
	r.reserved = true
	return true
}

func (r *captureRows[T]) add(row T) {
	if !r.reserved && len(r.current) == captureBlockSize {
		r.full = append(r.full, r.current)
		r.current = make([]T, 0, captureBlockSize)
	}
	r.current = append(r.current, row)
}

func (r *captureRows[T]) finish() []T {
	if len(r.full) == 0 {
		return r.current
	}
	rows := make([]T, 0, len(r.full)*captureBlockSize+len(r.current))
	for _, block := range r.full {
		rows = append(rows, block...)
	}
	return append(rows, r.current...)
}

func Capture(ctx context.Context, conn string, include, exclude []string, includeFK bool) (*snapshot.Snapshot, []snapshot.Routine, error) {
	db, err := pgx.Connect(ctx, conn)
	if err != nil {
		return nil, nil, stageError(ctx, "cannot connect to PostgreSQL; check DATABASE_URL and server availability", err)
	}
	defer func() { _ = db.Close(context.Background()) }()
	tx, err := db.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.RepeatableRead, AccessMode: pgx.ReadOnly})
	if err != nil {
		return nil, nil, stageError(ctx, "cannot start catalog snapshot", err)
	}
	defer func() { _ = tx.Rollback(context.Background()) }()
	// Compiling the large catalog query can cost more than executing it once.
	if _, err = tx.Exec(ctx, "SET LOCAL jit = off"); err != nil {
		return nil, nil, stageError(ctx, "cannot configure catalog snapshot", err)
	}
	var database string
	var version int
	if err = tx.QueryRow(ctx, "SELECT current_database(),current_setting('server_version_num')::int").Scan(&database, &version); err != nil {
		return nil, nil, stageError(ctx, "cannot read database metadata", err)
	}

	include = schemaNames(include)
	exclude = slices.DeleteFunc(schemaNames(exclude), func(name string) bool { return slices.Contains(include, name) })
	if exclude == nil {
		exclude = []string{}
	}
	s := snapshot.New(database, include, exclude)
	s.DatabaseIdentity = databaseIdentity(ctx, tx, database)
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
	rows, err := tx.Query(ctx, catalogQuery(version), include, exclude, includeFK)
	if err != nil {
		return nil, nil, stageError(ctx, "cannot query PostgreSQL catalogs", err)
	}
	var category pgtype.DriverBytes
	var data pgtype.DriverBytes
	var routines []snapshot.Routine
	type objectRow struct {
		snapshot.Object
		SQL string
	}
	type columnRow struct {
		snapshot.Column
		TypeOID string
	}
	var object objectRow
	var column columnRow
	var edge snapshot.Relationship
	var decoder catalogRowDecoder
	objects := captureRows[snapshot.Object]{current: s.Objects}
	columns := captureRows[snapshot.Column]{current: s.Columns}
	relationships := captureRows[snapshot.Relationship]{current: s.Relationships}
	// Decode the borrowed bytes inside the callback, before the next row.
	// Reset reused targets because JSON nulls leave scalar fields unchanged.
	_, err = pgx.ForEachRow(rows, []any{&category, &data}, func() error {
		switch string(category) {
		case "catalog_relation", "hidden_relation":
			var name string
			if err := decoder.decode(data, &name); err != nil {
				return err
			}
			if string(category) == "catalog_relation" {
				s.CatalogRelations[name] = true
			} else {
				s.HiddenRelations[name] = true
			}
		case "rowtype_relation":
			var typ struct{ Name, Schema, Relation string }
			if err := decoder.decode(data, &typ); err != nil {
				return err
			}
			if s.RowtypeRelations[typ.Name] == nil {
				s.RowtypeRelations[typ.Name] = map[string]string{}
			}
			s.RowtypeRelations[typ.Name][typ.Schema] = typ.Relation
		case "call_type":
			var typ struct {
				snapshot.CallTypeInfo
				Name, Schema, OID string
				Visible           bool
			}
			if err := decoder.decode(data, &typ); err != nil {
				return err
			}
			if s.CallTypes[typ.Name] == nil {
				s.CallTypes[typ.Name] = map[string]string{}
			}
			s.CallTypes[typ.Name][typ.Schema] = typ.OID
			s.CallTypeInfo[typ.OID] = typ.CallTypeInfo
			if typ.Visible {
				s.VisibleCallTypes[typ.Name] = typ.OID
			}
		case "explicit_cast":
			var cast struct{ Source, Target, Method string }
			if err := decoder.decode(data, &cast); err != nil {
				return err
			}
			s.ExplicitCasts[[2]string{cast.Source, cast.Target}] = cast.Method
		case "visible_relation":
			var r struct{ ID, Name string }
			if err := decoder.decode(data, &r); err != nil {
				return err
			}
			s.VisibleRelations[r.Name] = r.ID
		case "set_returning_operator":
			var name string
			if err := decoder.decode(data, &name); err != nil {
				return err
			}
			s.SetReturningOps[name] = true
		case "scalar_builtin_function":
			var name string
			if err := decoder.decode(data, &name); err != nil {
				return err
			}
			s.ScalarBuiltinFunctions[name] = true
		case "pinned_set_function":
			var name string
			if err := decoder.decode(data, &name); err != nil {
				return err
			}
			s.PinnedSetFunctions[name] = true
		case "series_overload_view", "scalar_range_shadow":
			var row struct {
				ID, Name, Schema         string
				Visible                  bool
				InputCount, DefaultCount int
				ArgNames, ArgModes       []string
			}
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			overloads := s.SeriesOverloadViews
			if string(category) == "scalar_range_shadow" {
				overloads = s.ScalarRangeShadows
			}
			overloads[row.ID] = append(overloads[row.ID], snapshot.ViewOverload{
				Name: row.Name, Schema: row.Schema, Visible: row.Visible,
				Parameters: callParameters("f", row.InputCount, row.DefaultCount, row.ArgNames, row.ArgModes),
			})
		case "object":
			object = objectRow{}
			if err := decoder.decode(data, &object); err != nil {
				return err
			}
			objects.add(object.Object)
			if object.SQL != "" {
				s.Definitions = append(s.Definitions, snapshot.Definition{OwnerID: object.ID, SQL: object.SQL})
			}
		case "type_shape":
			var row struct {
				snapshot.TypeShape
				OID string
			}
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			s.TypeShapes[row.OID] = row.TypeShape
			if row.Relation != "" {
				s.RelationTypes[row.Relation] = row.OID
			}
		case "inherited_row_type":
			var row struct{ Child, Parent string }
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			s.InheritedRowTypes[row.Child] = append(s.InheritedRowTypes[row.Child], row.Parent)
		case "implicit_row_cast":
			var row struct{ Source, Target string }
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			s.ImplicitRowCasts[row.Source] = append(s.ImplicitRowCasts[row.Source], row.Target)
		case "edge_count":
			var count int64
			if decoder.decode(data, &count) == nil {
				relationships.reserve(count)
			}
		case "column_count":
			var count int64
			if decoder.decode(data, &count) == nil && columns.reserve(count) {
				s.ColumnTypes = make(map[string]string, int(count))
			}
		case "column":
			column = columnRow{}
			if err := decoder.decode(data, &column); err != nil {
				return err
			}
			columns.add(column.Column)
			s.ColumnTypes[column.ID] = column.TypeOID
		case "constraint_index":
			var row struct{ ID, SQL string }
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			if s.ConstraintIndexSQL == nil {
				s.ConstraintIndexSQL = map[string]string{}
			}
			s.ConstraintIndexSQL[row.ID] = row.SQL
		case "routine", "catalog_overload":
			var row struct {
				snapshot.Routine
				InputCount, DefaultCount int
				ArgNames, ArgModes       []string
				Visible                  bool
			}
			if err := decoder.decode(data, &row); err != nil {
				return err
			}
			if row.Visible {
				s.VisibleRoutines[row.ID] = true
			}
			kind, detail := "function", row.Language+" returns "+row.Returns
			if row.Kind == "p" {
				kind, detail = "procedure", row.Language
			}
			row.Routine.CallParameters = callParameters(row.Kind, row.InputCount, row.DefaultCount, row.ArgNames, row.ArgModes)
			row.Kind = kind
			if string(category) == "catalog_overload" {
				s.CatalogOverloads = append(s.CatalogOverloads, row.Routine)
				return nil
			}
			objects.add(snapshot.Object{ID: row.ID, Schema: row.Schema, Name: row.Name + "(" + row.Args + ")", Kind: kind, Detail: detail})
			row.Routine.ServerVersion = version
			routines = append(routines, row.Routine)
			if sql := cmp.Or(row.Definition, row.Body); sql != "" {
				s.Definitions = append(s.Definitions, snapshot.Definition{OwnerID: row.ID, SQL: sql})
			}
		case "edge":
			edge = snapshot.Relationship{}
			if err := decoder.decode(data, &edge); err != nil {
				return err
			}
			relationships.add(edge)
		default:
			return fmt.Errorf("unexpected catalog record %q", category)
		}
		return nil
	})
	if err != nil {
		return nil, nil, stageError(ctx, "cannot read catalog snapshot", err)
	}
	if err = tx.Commit(ctx); err != nil {
		return nil, nil, stageError(ctx, "cannot complete catalog snapshot", err)
	}
	s.Objects = objects.finish()
	s.Columns = columns.finish()
	s.Relationships = relationships.finish()
	slices.SortFunc(s.Objects, func(a, b snapshot.Object) int { return cmp.Compare(a.ID, b.ID) })
	slices.SortFunc(s.Columns, func(a, b snapshot.Column) int {
		return cmp.Or(cmp.Compare(a.ObjectID, b.ObjectID), cmp.Compare(a.Position, b.Position))
	})
	slices.SortFunc(s.Relationships, func(a, b snapshot.Relationship) int {
		return cmp.Or(cmp.Compare(cmp.Or(a.ConstraintID, a.ID), cmp.Or(b.ConstraintID, b.ID)), cmp.Compare(a.Position, b.Position))
	})
	slices.SortFunc(s.Definitions, func(a, b snapshot.Definition) int { return cmp.Compare(a.OwnerID, b.OwnerID) })
	slices.SortFunc(routines, func(a, b snapshot.Routine) int { return cmp.Compare(a.ID, b.ID) })
	return s, routines, nil
}

func callParameters(kind string, inputs, defaults int, names, modes []string) []snapshot.CallParameter {
	params := make([]snapshot.CallParameter, 0, inputs)
	seenInputs := 0
	for i := range max(inputs, len(modes)) {
		mode := "i"
		if len(modes) > 0 {
			mode = modes[i]
		}
		input := mode != "o" && mode != "t"
		if input {
			seenInputs++
		} else if kind != "p" {
			continue
		}
		p := snapshot.CallParameter{Mode: mode, Defaulted: input && seenInputs > inputs-defaults, Variadic: mode == "v"}
		if len(names) > 0 {
			p.Name = names[i]
		}
		params = append(params, p)
	}
	return params
}
