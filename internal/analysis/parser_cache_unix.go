//go:build darwin || linux

package analysis

import (
	"errors"
	"os"
	"path/filepath"
	"syscall"

	"github.com/tetratelabs/wazero"
)

const diskParserCacheSupported = true

func parserCompilationCache() wazero.CompilationCache {
	if os.Getenv(parserCacheEnv) == "off" {
		return nil
	}
	base, err := os.UserCacheDir()
	if err != nil || !filepath.IsAbs(base) || !cacheParent(filepath.Clean(base)) {
		return nil
	}
	dir := filepath.Join(base, "postgres-viz")
	if !makePrivateCacheDir(dir) {
		return nil
	}
	dir = filepath.Join(dir, "parser")
	if !makePrivateCacheDir(dir) || !privateCacheContents(dir) {
		return nil
	}
	cache, err := wazero.NewCompilationCacheWithDir(dir)
	if err != nil {
		return nil
	}
	return cache
}

// Verify each ancestor before using it. In a sticky directory like /tmp,
// another user can create entries but cannot replace directories we own.
func cacheParent(path string) bool {
	if parent := filepath.Dir(path); parent != path && !cacheParent(parent) {
		return false
	}
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		_ = os.Mkdir(path, 0o700)
		info, err = os.Lstat(path)
	}
	if err != nil || !info.IsDir() {
		return false
	}
	owner := info.Sys().(*syscall.Stat_t).Uid
	return (owner == 0 || owner == uint32(os.Geteuid())) &&
		(info.Mode().Perm()&0o022 == 0 || info.Mode()&os.ModeSticky != 0)
}

func makePrivateCacheDir(path string) bool {
	_ = os.Mkdir(path, 0o700)
	info, err := os.Lstat(path)
	return err == nil && info.IsDir() && privateCacheEntry(info)
}

func privateCacheEntry(info os.FileInfo) bool {
	stat := info.Sys().(*syscall.Stat_t)
	return stat.Uid == uint32(os.Geteuid()) && info.Mode().Perm()&0o077 == 0
}

// wazero reads native code from version-specific subdirectories. Reject
// symlinks, hard links and entries readable or writable by other users.
func privateCacheContents(dir string) bool {
	versions, err := os.ReadDir(dir)
	if err != nil {
		return false
	}
	for _, version := range versions {
		info, err := version.Info()
		if err != nil || !info.IsDir() || !privateCacheEntry(info) {
			return false
		}
		files, err := os.ReadDir(filepath.Join(dir, version.Name()))
		if err != nil {
			return false
		}
		for _, file := range files {
			info, err := file.Info()
			if err != nil {
				if errors.Is(err, os.ErrNotExist) {
					continue // A concurrent compiler can rename its temporary file.
				}
				return false
			}
			if !info.Mode().IsRegular() || !privateCacheEntry(info) || info.Sys().(*syscall.Stat_t).Nlink != 1 {
				return false
			}
		}
	}
	return true
}
