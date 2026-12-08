# PostgreSQL WASM parser

These are the WASM adapter, parser bindings, error type, and embedded modules from
`github.com/wasilibs/go-pgquery@v0.0.0-20261117022153-47142ee672c1`. The upstream
runtime has no configuration hook for a persistent wazero compilation cache.
The parser worker initializes this copy with a cache when its private directory
is available. Direct callers initialize the same runtime without a disk cache.

To refresh the copy, use `go mod download -json github.com/wasilibs/go-pgquery@VERSION`
and copy `pg_query.go`, `parser/{parser.go,parser_wazero.go}`,
`internal/{pgerror/error.go,wasm/*}`, `LICENSE`, `NOTICE.txt`, and
`internal/cparser/COPYRIGHT` (as `COPYRIGHT`). Keep the WebAssembly artifacts
unchanged. Adjust the import paths and package name, keep the WASM backend
selected, and retain the `parser.Init` runtime configuration hook.
Update the version in `scripts/package-release.mjs` so CLI and VS Code archives
include the upstream notices.

| Embedded module | SHA-256 |
| --- | --- |
| `internal/wasm/libpg_query.so` | `8cdc5236e2f89d1daef3728297ecf028cd68ef6fe2c6a4bfebf8094588b8c83b` |
| `internal/wasm/memory.wasm` | `e8742208966f8e41c9e692ce44cec83574a4c314f7f1d31b504ed5ce8dafc542` |
