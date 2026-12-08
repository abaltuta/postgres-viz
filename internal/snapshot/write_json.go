package snapshot

import (
	"bufio"
	"encoding/json"
	"io"
	"unicode/utf8"
)

const (
	snapshotRowsPerChunk = 64
	textChunkSize        = 64 << 10
	textFragmentSize     = 16 << 10
)

func writeSnapshotJSON(dst io.Writer, s *Snapshot) error {
	header := struct {
		Format           string  `json:"format"`
		Version          int     `json:"version"`
		CapturedAt       string  `json:"capturedAt"`
		Database         string  `json:"database"`
		DatabaseIdentity string  `json:"databaseIdentity,omitempty"`
		Schemas          Filters `json:"schemas"`
	}{s.Format, s.Version, s.CapturedAt, s.Database, s.DatabaseIdentity, s.Schemas}
	b, err := json.Marshal(header)
	if err != nil {
		return err
	}
	w := bufio.NewWriterSize(snapshotOutput{dst}, 64<<10)
	// All required arrays are non-nil after validation. The buffered writer
	// retains output errors from delimiters and reports them on Flush.
	_, _ = w.Write(b[:len(b)-1])
	if err := writeObjects(w, s.Objects); err != nil {
		return err
	}
	if err := writeSnapshotArray(w, `,"columns":[`, s.Columns); err != nil {
		return err
	}
	if err := writeSnapshotArray(w, `,"relationships":[`, s.Relationships); err != nil {
		return err
	}
	if err := writeDefinitions(w, s.Definitions); err != nil {
		return err
	}
	if err := writeSnapshotArray(w, `,"evidence":[`, s.Evidence); err != nil {
		return err
	}
	if err := writeSnapshotArray(w, `,"diagnostics":{"warnings":[`, s.Diagnostics.Warnings); err != nil {
		return err
	}
	if err := writeSnapshotArray(w, `,"unresolved":[`, s.Diagnostics.Unresolved); err != nil {
		return err
	}
	_, _ = w.WriteString("}}\n")
	return w.Flush()
}

func writeSnapshotArray[T any](w *bufio.Writer, opening string, rows []T) error {
	_, _ = w.WriteString(opening)
	enc := json.NewEncoder(jsonContents{w})
	// Reuse the slice header across calls to Encode.
	var chunk []T
	for i := 0; i < len(rows); i += snapshotRowsPerChunk {
		if i != 0 {
			_ = w.WriteByte(',')
		}
		chunk = rows[i:min(i+snapshotRowsPerChunk, len(rows))]
		if err := enc.Encode(&chunk); err != nil {
			return err
		}
	}
	return w.WriteByte(']')
}

func writeObjects(w *bufio.Writer, rows []Object) error {
	_, _ = w.WriteString(`,"objects":[`)
	enc := json.NewEncoder(jsonContents{w})
	for i := 0; i < len(rows); {
		if i != 0 {
			_ = w.WriteByte(',')
		}
		if len(rows[i].Detail) >= textChunkSize {
			if err := writeLargeObject(w, enc, rows[i]); err != nil {
				return err
			}
			i++
			continue
		}
		end, size := i, 0
		for end < min(i+snapshotRowsPerChunk, len(rows)) {
			size += len(rows[end].Detail)
			if end != i && size >= textFragmentSize {
				break
			}
			end++
		}
		if err := enc.Encode(rows[i:end]); err != nil {
			return err
		}
		i = end
	}
	return w.WriteByte(']')
}

func writeLargeObject(w *bufio.Writer, enc *json.Encoder, o Object) error {
	// Detail is the last field in the JSON record. Let the usual encoder
	// handle all preceding fields, including the optional parent ID.
	detail := o.Detail
	o.Detail = ""
	b, err := json.Marshal(o)
	if err != nil {
		return err
	}
	_, _ = w.Write(b[:len(b)-1])
	_, _ = w.WriteString(`,"detail":"`)
	if err := writeStringFragments(enc, detail); err != nil {
		return err
	}
	_, err = w.WriteString(`"}`)
	return err
}

func writeDefinitions(w *bufio.Writer, rows []Definition) error {
	_, _ = w.WriteString(`,"definitions":[`)
	enc := json.NewEncoder(jsonContents{w})
	for i := 0; i < len(rows); {
		if i != 0 {
			_ = w.WriteByte(',')
		}
		if len(rows[i].SQL) >= textChunkSize {
			if err := writeLargeDefinition(w, enc, rows[i]); err != nil {
				return err
			}
			i++
			continue
		}
		// Limit the combined SQL size of a batch as well as its record count.
		end, size := i, 0
		for end < min(i+snapshotRowsPerChunk, len(rows)) {
			size += len(rows[end].SQL)
			if end != i && size >= textFragmentSize {
				break
			}
			end++
		}
		if err := enc.Encode(rows[i:end]); err != nil {
			return err
		}
		i = end
	}
	return w.WriteByte(']')
}

func writeLargeDefinition(w *bufio.Writer, enc *json.Encoder, d Definition) error {
	owner, err := json.Marshal(d.OwnerID)
	if err != nil {
		return err
	}
	_, _ = w.WriteString(`{"ownerId":`)
	_, _ = w.Write(owner)
	_, _ = w.WriteString(`,"sql":"`)
	if err := writeStringFragments(enc, d.SQL); err != nil {
		return err
	}
	_, err = w.WriteString(`"}`)
	return err
}

func writeStringFragments(enc *json.Encoder, text string) error {
	for len(text) != 0 {
		n := min(textFragmentSize, len(text))
		// Extend up to three bytes to finish any rune crossing the boundary.
		// Bound the lookahead even if the remaining bytes are malformed UTF-8.
		limit := min(n+utf8.UTFMax-1, len(text))
		for n < limit && !utf8.RuneStart(text[n]) {
			n++
		}
		if err := enc.Encode(text[:n]); err != nil {
			return err
		}
		text = text[n:]
	}
	return nil
}

// Encode writes one complete array or string per call. Strip its brackets or
// quotes and the trailing newline to concatenate the encoded contents.
type jsonContents struct{ dst io.Writer }

func (w jsonContents) Write(b []byte) (int, error) {
	if _, err := w.dst.Write(b[1 : len(b)-2]); err != nil {
		return 0, err
	}
	return len(b), nil
}

// bufio.Writer can bypass its buffer for large writes.
type snapshotOutput struct{ io.Writer }

func (w snapshotOutput) Write(b []byte) (int, error) {
	n, err := w.Writer.Write(b)
	if err == nil && n < len(b) {
		err = io.ErrShortWrite
	}
	return n, err
}
