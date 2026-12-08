package snapshot

import (
	"bufio"
	"encoding/json"
	"io"
	"slices"
)

// WriteJSON writes a reference report followed by a newline.
func (r References) WriteJSON(w io.Writer) error {
	if len(r.Paths) < 2 || !slices.ContainsFunc(r.Paths, func(path []Hop) bool { return len(path) > 1 }) {
		return json.NewEncoder(w).Encode(r)
	}
	header, err := json.Marshal(struct {
		Database string `json:"database"`
		Column   Column `json:"column,omitzero"`
		Object   Object `json:"object,omitzero"`
	}{r.Database, r.Column, r.Object})
	if err != nil {
		return err
	}
	buf := bufio.NewWriterSize(w, 16<<10)
	if _, err := buf.Write(header[:len(header)-1]); err != nil {
		return err
	}
	if _, err := buf.WriteString(`,"paths":[`); err != nil {
		return err
	}
	// QueryReferences emits the one-hop path before all its two-hop paths.
	var first Hop
	var encodedFirst []byte
	for i, path := range r.Paths {
		if i > 0 {
			if err := buf.WriteByte(','); err != nil {
				return err
			}
		}
		if path == nil {
			if _, err := buf.WriteString("null"); err != nil {
				return err
			}
			continue
		}
		if err := buf.WriteByte('['); err != nil {
			return err
		}
		for j, hop := range path {
			if j > 0 {
				if err := buf.WriteByte(','); err != nil {
					return err
				}
			}
			data := encodedFirst
			if j > 0 || data == nil || !sameReferenceHop(first, hop) {
				data, err = json.Marshal(hop)
				if err != nil {
					return err
				}
				if j == 0 {
					first, encodedFirst = hop, data
				}
			}
			if _, err := buf.Write(data); err != nil {
				return err
			}
		}
		if err := buf.WriteByte(']'); err != nil {
			return err
		}
	}
	if _, err := buf.WriteString("]}\n"); err != nil {
		return err
	}
	return buf.Flush()
}

func sameReferenceHop(a, b Hop) bool {
	return a.Relationship == b.Relationship && a.SourceName == b.SourceName && a.TargetName == b.TargetName &&
		a.Definition == b.Definition && (a.Evidence == nil) == (b.Evidence == nil) && slices.Equal(a.Evidence, b.Evidence)
}
