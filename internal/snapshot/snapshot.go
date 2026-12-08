package snapshot

import (
	"cmp"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"time"
	"unicode/utf16"
)

type Object struct {
	ID       string `json:"id"`
	Schema   string `json:"schema"`
	Name     string `json:"name"`
	Kind     string `json:"kind"`
	ParentID string `json:"parentId,omitempty" snapshot:"nonempty"`
	Detail   string `json:"detail,omitempty"`
}

type Column struct {
	ID       string `json:"id"`
	ObjectID string `json:"objectId"`
	Name     string `json:"name"`
	Type     string `json:"type"`
	Position int    `json:"position"`
}

type Relationship struct {
	ID           string `json:"id"`
	Source       string `json:"source"`
	Target       string `json:"target"`
	Kind         string `json:"kind"`
	Provenance   string `json:"provenance"`
	ConstraintID string `json:"constraintId,omitempty"`
	Position     int    `json:"position,omitempty"`
}

type Definition struct {
	OwnerID string `json:"ownerId"`
	SQL     string `json:"sql"`
}

type Evidence struct {
	ID             string `json:"id"`
	RelationshipID string `json:"relationshipId"`
	OwnerID        string `json:"ownerId"`
	Provenance     string `json:"provenance"`
	Snippet        string `json:"snippet"`
	Start          *int   `json:"start,omitempty"`
	End            *int   `json:"end,omitempty"`
}

type Diagnostic struct {
	OwnerID      string   `json:"ownerId"`
	Identifier   string   `json:"identifier"`
	Reason       string   `json:"reason"`
	Snippet      string   `json:"snippet"`
	CandidateIDs []string `json:"candidateIds,omitempty"`
}

type Diagnostics struct {
	Warnings   []string     `json:"warnings"`
	Unresolved []Diagnostic `json:"unresolved"`
}

type Filters struct {
	Include []string `json:"include" snapshot:"nullable"`
	Exclude []string `json:"exclude"`
}

type Snapshot struct {
	Format           string         `json:"format"`
	Version          int            `json:"version"`
	CapturedAt       string         `json:"capturedAt"`
	Database         string         `json:"database"`
	DatabaseIdentity string         `json:"databaseIdentity,omitempty" snapshot:"nonempty"`
	Schemas          Filters        `json:"schemas"`
	Objects          []Object       `json:"objects"`
	Columns          []Column       `json:"columns"`
	Relationships    []Relationship `json:"relationships"`
	Definitions      []Definition   `json:"definitions"`
	Evidence         []Evidence     `json:"evidence"`
	Diagnostics      Diagnostics    `json:"diagnostics"`

	// VisibleRelations records bindings for unqualified names in pg_get_viewdef
	// under the capture connection's search_path. Used only during analysis.
	VisibleRelations map[string]string `json:"-"`
	// Non-pinned generate_series dependencies by view, including excluded schemas.
	SeriesOverloadViews    map[string][]ViewOverload    `json:"-"`
	ScalarRangeShadows     map[string][]ViewOverload    `json:"-"`
	PinnedSetFunctions     map[string]bool              `json:"-"`
	CatalogRelations       map[string]bool              `json:"-"`
	HiddenRelations        map[string]bool              `json:"-"` // omitted non-catalog relations sharing a captured name
	RowtypeRelations       map[string]map[string]string `json:"-"` // type name -> schema -> captured relation ID, empty for other types
	CatalogOverloads       []Routine                    `json:"-"`
	CallTypes              map[string]map[string]string `json:"-"` // type name -> schema -> OID
	VisibleCallTypes       map[string]string            `json:"-"` // unqualified casts in deparsed definitions
	CallTypeInfo           map[string]CallTypeInfo      `json:"-"` // type OID -> function-style cast metadata
	ExplicitCasts          map[[2]string]string         `json:"-"` // source and target OIDs -> cast method
	VisibleRoutines        map[string]bool              `json:"-"` // unqualified calls in deparsed definitions
	ColumnTypes            map[string]string            `json:"-"` // column ID -> type OID
	RelationTypes          map[string]string            `json:"-"` // relation ID -> row type OID
	TypeShapes             map[string]TypeShape         `json:"-"` // type OID -> composite, array, or domain identity
	InheritedRowTypes      map[string][]string          `json:"-"` // row type OID -> ancestor row type OIDs
	ImplicitRowCasts       map[string][]string          `json:"-"` // row type OID -> direct implicit cast target type OIDs
	SetReturningOps        map[string]bool              `json:"-"` // operator name -> at least one set-returning overload
	ScalarBuiltinFunctions map[string]bool              `json:"-"` // pg_catalog function name -> all overloads return one value and are not aggregates
	ConstraintIndexSQL     map[string]string            `json:"-"` // exclusion constraint -> backing index definition
}

type ViewOverload struct {
	Name, Schema string
	Visible      bool
	Parameters   []CallParameter
}

type CallTypeInfo struct {
	StringType bool
	CastTarget bool
}

type TypeShape struct {
	Relation, Element, Base, Array string
	Composite                      bool
	Fields                         []TypeField // Fields of a composite without a captured relation.
}

type TypeField struct{ Name, TypeOID string }

// Routine contains catalog metadata used during analysis, never connection details.
type Routine struct {
	Kind                                                        string
	ID, Schema, Name, Args, Language, Body, Definition, Returns string
	HasSQLBody                                                  bool
	ServerVersion                                               int
	CallParameters                                              []CallParameter
	SearchPath                                                  []string // nil means the caller supplies the search path
	VariableConflict                                            string   // function-local plpgsql.variable_conflict
	InputTypes                                                  *string  // pg_proc.proargtypes, used to compare overload identities
	ReturnType                                                  string
	VariadicType                                                string
	SetReturning                                                bool
	Aggregate                                                   bool
	ArgRelations                                                []string          // declaration order, including OUT; empty IDs denote uncaptured or scalar types
	ArgTypes                                                    []string          // type OIDs in declaration order, including OUT
	TransitionRelations                                         map[string]string // a present empty ID denotes an unresolved transition alias
}

// CallParameter describes a parameter supplied by the caller. Procedures include OUT slots.
type CallParameter struct {
	Name                string
	Mode                string // pg_proc.proargmodes
	Defaulted, Variadic bool
}

func New(database string, include, exclude []string) *Snapshot {
	if exclude == nil {
		exclude = []string{}
	}
	return &Snapshot{Format: "postgres-viz", Version: 1, CapturedAt: time.Now().UTC().Format(time.RFC3339Nano), Database: database, Schemas: Filters{include, exclude}, Objects: []Object{}, Columns: []Column{}, Relationships: []Relationship{}, Definitions: []Definition{}, Evidence: []Evidence{}, Diagnostics: Diagnostics{[]string{}, []Diagnostic{}}}
}

var procedureDefinition = regexp.MustCompile(`(?i)^\s*CREATE\s+(?:OR\s+REPLACE\s+)?PROCEDURE\s`)
var captureTimestampPattern = regexp.MustCompile(`^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$`)
var databaseIdentityPattern = regexp.MustCompile(`^[0-9a-f]{64}$`)

const maxSafeInteger = 1<<53 - 1

func Read(b []byte) (*Snapshot, error) {
	var s Snapshot
	if err := decodeSnapshot(b, &s); err != nil {
		return nil, err
	}
	if err := s.Validate(); err != nil {
		return nil, err
	}
	defs := map[string]string{}
	for _, d := range s.Definitions {
		defs[d.OwnerID] = d.SQL
	}
	for i, o := range s.Objects {
		if o.Kind == "function" && procedureDefinition.MatchString(defs[o.ID]) {
			s.Objects[i].Kind = "procedure"
		}
	}
	return &s, nil
}

func (s *Snapshot) Validate() error {
	if s.Format != "postgres-viz" {
		return errors.New("expected postgres-viz snapshot")
	}
	if s.Version != 1 {
		return fmt.Errorf("unsupported snapshot version %d", s.Version)
	}
	if s.DatabaseIdentity != "" && !databaseIdentityPattern.MatchString(s.DatabaseIdentity) {
		return errors.New("invalid database identity")
	}
	// time.Parse also accepts some forms outside RFC 3339.
	if _, err := time.Parse(time.RFC3339Nano, s.CapturedAt); err != nil || !captureTimestampPattern.MatchString(s.CapturedAt) {
		return errors.New("invalid capture timestamp")
	}
	if s.Schemas.Exclude == nil || s.Objects == nil || s.Columns == nil || s.Relationships == nil || s.Definitions == nil || s.Evidence == nil || s.Diagnostics.Warnings == nil || s.Diagnostics.Unresolved == nil {
		return errors.New("missing required snapshot collection")
	}
	type idKind uint8
	const (
		_ idKind = iota
		objectID
		columnID
		relationshipID
		evidenceID
	)
	type idEntry struct {
		index int
		kind  idKind
	}
	ids := make(map[string]idEntry, len(s.Objects)+len(s.Columns)+len(s.Relationships)+len(s.Evidence))
	object := func(id string) Object {
		if entry := ids[id]; entry.kind == objectID {
			return s.Objects[entry.index]
		}
		return Object{}
	}
	columnOwner := func(id string) string {
		if entry := ids[id]; entry.kind == columnID {
			return s.Columns[entry.index].ObjectID
		}
		return ""
	}
	relationshipSource := func(id string) string {
		if entry := ids[id]; entry.kind == relationshipID {
			return s.Relationships[entry.index].Source
		}
		return ""
	}
	addID := func(id string, kind idKind, index int) bool {
		if id == "" || ids[id].kind != 0 {
			return false
		}
		ids[id] = idEntry{index: index, kind: kind}
		return true
	}
	relations := []string{"table", "foreign", "view", "matview"}
	for i, o := range s.Objects {
		if !addID(o.ID, objectID, i) || (!slices.Contains(relations, o.Kind) && !slices.Contains([]string{"function", "procedure", "constraint", "index", "trigger", "policy"}, o.Kind)) {
			return fmt.Errorf("invalid object %q", o.ID)
		}
	}
	for _, o := range s.Objects {
		if o.ParentID != "" && (!slices.Contains(relations, object(o.ParentID).Kind) || !slices.Contains([]string{"constraint", "trigger", "index", "policy"}, o.Kind)) {
			return fmt.Errorf("invalid parent for %q", o.ID)
		}
	}
	type pos struct {
		owner string
		ord   int
	}
	var positions map[pos]bool
	if !slices.IsSortedFunc(s.Columns, func(a, b Column) int {
		return cmp.Or(cmp.Compare(a.ObjectID, b.ObjectID), cmp.Compare(a.Position, b.Position))
	}) {
		positions = make(map[pos]bool, len(s.Columns))
	}
	var previous pos
	for i, c := range s.Columns {
		k := pos{c.ObjectID, c.Position}
		if !addID(c.ID, columnID, i) || c.Position < 1 || int64(c.Position) > maxSafeInteger || k == previous || positions[k] || !slices.Contains(relations, object(c.ObjectID).Kind) {
			return fmt.Errorf("invalid column %q", c.ID)
		}
		if positions != nil {
			positions[k] = true
		}
		previous = k
	}
	endpoint := func(id string) bool {
		kind := ids[id].kind
		return kind == objectID || kind == columnID
	}
	validOrigin := func(p string) bool { return p == "catalog" || p == "parsed" || p == "fallback" }
	type fkGroup struct {
		target string
		count  int
		seen   map[int]bool
	}
	fks := map[string]fkGroup{}
	for i, e := range s.Relationships {
		if !addID(e.ID, relationshipID, i) || !endpoint(e.Source) || !endpoint(e.Target) || !validOrigin(e.Provenance) || !slices.Contains([]string{"selects", "reads", "inserts", "updates", "deletes", "writes", "modifies", "calls", "executes", "update-of", "fk", "constrains", "indexes", "default", "depends-on"}, e.Kind) {
			return fmt.Errorf("invalid relationship %q", e.ID)
		}
		if int64(e.Position) < -maxSafeInteger || int64(e.Position) > maxSafeInteger {
			return fmt.Errorf("invalid relationship position on %q", e.ID)
		}
		if e.Kind == "fk" {
			constraint := object(e.ConstraintID)
			sourceTable, targetTable := columnOwner(e.Source), columnOwner(e.Target)
			if constraint.Kind != "constraint" || sourceTable == "" || targetTable == "" || sourceTable != constraint.ParentID || e.Position < 1 {
				return fmt.Errorf("invalid foreign key %q", e.ID)
			}
			group := fks[e.ConstraintID]
			if group.count == 0 {
				group.target = targetTable
			}
			if group.target != targetTable || (group.seen == nil && e.Position <= group.count) || group.seen[e.Position] {
				return fmt.Errorf("invalid foreign key mapping %q", e.ConstraintID)
			}
			// Until the first gap, the count tracks every position seen.
			if group.seen == nil && e.Position != group.count+1 {
				group.seen = make(map[int]bool)
				for n := 1; n <= group.count; n++ {
					group.seen[n] = true
				}
			}
			if group.seen != nil {
				group.seen[e.Position] = true
			}
			group.count++
			fks[e.ConstraintID] = group
		}
	}
	for k, group := range fks {
		if group.seen == nil {
			continue
		}
		for n := 1; n <= group.count; n++ {
			if !group.seen[n] {
				return fmt.Errorf("missing foreign key position on %s", k)
			}
		}
	}
	lengths := make(map[string]int, len(s.Definitions))
	for _, d := range s.Definitions {
		_, dup := lengths[d.OwnerID]
		if dup || ids[d.OwnerID].kind != objectID {
			return fmt.Errorf("invalid definition %q", d.OwnerID)
		}
		length := 0
		for _, r := range d.SQL {
			length += utf16.RuneLen(r)
		}
		lengths[d.OwnerID] = length
	}
	for _, e := range s.Evidence {
		size, ok := lengths[e.OwnerID]
		if !addID(e.ID, evidenceID, 0) || !ok || relationshipSource(e.RelationshipID) != e.OwnerID || !validOrigin(e.Provenance) {
			return fmt.Errorf("invalid evidence %q", e.ID)
		}
		if e.Start != nil || e.End != nil {
			if e.Start == nil || e.End == nil || *e.Start < 0 || *e.End < *e.Start || *e.End > size {
				return fmt.Errorf("invalid evidence range on %q", e.ID)
			}
		}
	}
	for _, d := range s.Diagnostics.Unresolved {
		if ids[d.OwnerID].kind != objectID {
			return errors.New("invalid diagnostic owner")
		}
		for _, id := range d.CandidateIDs {
			if !endpoint(id) {
				return fmt.Errorf("unknown diagnostic candidate %q", id)
			}
		}
	}
	return nil
}

func (s *Snapshot) CompleteEvidence() {
	seen := map[string]bool{}
	defs := map[string]bool{}
	ids := map[string]bool{}
	reserve := func(id string) {
		// Only IDs beginning with e and a digit can match a generated ID.
		if len(id) >= 2 && id[0] == 'e' && id[1] >= '0' && id[1] <= '9' {
			ids[id] = true
		}
	}
	for _, o := range s.Objects {
		reserve(o.ID)
	}
	for _, c := range s.Columns {
		reserve(c.ID)
	}
	for _, r := range s.Relationships {
		reserve(r.ID)
	}
	for _, d := range s.Definitions {
		defs[d.OwnerID] = d.SQL != ""
	}
	for _, e := range s.Evidence {
		seen[e.RelationshipID] = true
		reserve(e.ID)
	}
	n := len(s.Evidence)
	for _, r := range s.Relationships {
		if !seen[r.ID] && defs[r.Source] {
			id := fmt.Sprintf("e%d", n)
			for ids[id] {
				n++
				id = fmt.Sprintf("e%d", n)
			}
			n++
			s.Evidence = append(s.Evidence, Evidence{ID: id, RelationshipID: r.ID, OwnerID: r.Source, Provenance: r.Provenance})
		}
	}
}

func Write(ctx context.Context, path string, s *Snapshot) error {
	return WriteWithWarnings(ctx, path, s, nil)
}

// WriteWithWarnings reports snapshot warnings after validation and before writing the file atomically.
// Errors writing warnings are ignored.
func WriteWithWarnings(ctx context.Context, path string, s *Snapshot, warnings io.Writer) error {
	if err := s.Validate(); err != nil {
		return err
	}
	if warnings != nil {
		for _, warning := range s.Diagnostics.Warnings {
			_, _ = fmt.Fprintln(warnings, warning)
		}
	}
	f, err := os.CreateTemp(filepath.Dir(path), ".postgres-viz-*")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(f.Name()) }()
	if err = writeSnapshotJSON(f, s); err == nil {
		err = f.Sync()
	}
	closeErr := f.Close()
	if err != nil {
		return err
	}
	if closeErr != nil {
		return closeErr
	}
	if err = ctx.Err(); err != nil {
		return err
	}
	return os.Rename(f.Name(), path)
}
