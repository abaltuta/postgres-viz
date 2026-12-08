//go:build !darwin && !linux

package analysis

import "github.com/tetratelabs/wazero"

const diskParserCacheSupported = false

func parserCompilationCache() wazero.CompilationCache { return nil }
