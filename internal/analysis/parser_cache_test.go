//go:build darwin || linux

package analysis

import (
	"context"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"reflect"
	"testing"
)

func TestParserCompilationCache(t *testing.T) {
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", dir)
	t.Setenv("XDG_CACHE_HOME", dir)
	t.Setenv("PGVIZ_PARSER_CACHE", "")
	base, err := os.UserCacheDir()
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(base, "postgres-viz", "parser")

	parse := func() any {
		t.Helper()
		p := &parser{ctx: context.Background()}
		defer p.close()
		res, err := p.parse("SELECT 42 AS value", false)
		if err != nil {
			t.Fatal(err)
		}
		return res
	}
	cold := parse()
	files := make(map[string]fs.FileInfo)
	err = filepath.WalkDir(path, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		info, err := d.Info()
		if err != nil {
			return err
		}
		if info.Mode().Perm()&0o077 != 0 {
			t.Errorf("cache entry %s has permissions %o", path, info.Mode().Perm())
		}
		if !d.IsDir() {
			files[path] = info
		}
		return nil
	})
	if err != nil || len(files) == 0 {
		t.Fatalf("first worker did not populate the cache: files=%v, error=%v", files, err)
	}
	if warm := parse(); !reflect.DeepEqual(warm, cold) {
		t.Fatalf("warm parser returned %v, want %v", warm, cold)
	}
	for file, old := range files {
		info, err := os.Stat(file)
		if err != nil {
			t.Fatal(err)
		}
		if !os.SameFile(old, info) {
			t.Fatalf("warm parser replaced cached file %s", file)
		}
		if err := os.WriteFile(file, []byte("WAZEVO"), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if recovered := parse(); !reflect.DeepEqual(recovered, cold) {
		t.Fatalf("parser with corrupt cache returned %v, want %v", recovered, cold)
	}

	// Refuse a non-private directory, including a symlink to another path.
	for _, mode := range []os.FileMode{0o755, 0} {
		if err := os.RemoveAll(path); err != nil {
			t.Fatal(err)
		}
		dst := path
		if mode == 0 {
			dst = filepath.Join(dir, "outside")
			mode = 0o700
		}
		if err := os.Mkdir(dst, mode); err != nil {
			t.Fatal(err)
		}
		if dst != path {
			if err := os.Symlink(dst, path); err != nil {
				t.Fatal(err)
			}
		}
		if fallback := parse(); !reflect.DeepEqual(fallback, cold) {
			t.Fatalf("parser with unusable cache returned %v, want %v", fallback, cold)
		}
		entries, err := os.ReadDir(dst)
		if err != nil || len(entries) != 0 {
			t.Fatalf("worker used unsafe cache %s: files=%v, error=%v", dst, entries, err)
		}
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	t.Setenv("PGVIZ_PARSER_CACHE", "off")
	if disabled := parse(); !reflect.DeepEqual(disabled, cold) {
		t.Fatalf("parser with cache disabled returned %v, want %v", disabled, cold)
	}
	if _, err := os.Lstat(path); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("worker with cache disabled touched %s: %v", path, err)
	}
}
