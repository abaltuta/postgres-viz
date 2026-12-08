# Rust CLI

`postgres-viz-rs` scans PostgreSQL, reads and writes snapshot v1, serves the existing viewer, and implements `find`, `refs` and `export-structure`. The catalog reader, SQL and PL/pgSQL resolvers, evidence generator, snapshot commands and HTTP server run in Rust. PostgreSQL syntax parsing uses the C library supplied by `pg_query` 6.1.1 in a killable child process. The Rust worker also handles version-specific PostgreSQL 18 and 19 DML syntax.

The Go executable remains the reference implementation. A compatibility helper is available when the Rust resolver cannot establish the necessary bindings for an input. Passing the integration suites establishes equivalence on those fixtures. The helper also covers cases outside the fixture matrix.

## Build and run

Run these commands from the repository root. The default build places the Rust CLI and its Go helper in `dist/`. Building the viewer needs the repository's Node and pnpm versions. The Rust build needs a C compiler and libclang for the PostgreSQL parser bindings.

```sh
mise exec -- pnpm install --frozen-lockfile
mise exec -- pnpm build

dist/postgres-viz demo --no-browser
PGVIZ_ANALYZER=native dist/postgres-viz scan --schema public --out public.pgviz.json
dist/postgres-viz find --file public.pgviz.json invoice
```

`scan` reads `DATABASE_URL` when the positional connection URI is omitted. In native-only mode, a capture outside the resolver's coverage exits with an error. For compatibility mode, put the Go helper alongside the executable or set `PGVIZ_ANALYZER` to its absolute path.

```sh
CGO_ENABLED=0 mise exec -- go build -trimpath -ldflags='-s -w' \
  -o rust/target/release/postgres-viz-analyzer ./rust/compat
```

Each scan reads the server in a read-only repeatable-read transaction. Compatibility analysis receives the captured catalog and private metadata over stdin. For connection options handled by the Go driver, such as `target_session_attrs=prefer-standby` or client certificate authentication, the helper receives the connection settings over stdin and performs the capture directly. Snapshot writes use a synced temporary file and atomic rename.

## Parity ledger

| Workflow | Native coverage and verification |
| --- | --- |
| Catalog | The CLI shares PostgreSQL version-aware catalog SQL with Go. Fixtures cover database identity, schema include/exclude filters, foreign-key filtering, system columns and hidden catalog entries. |
| SQL | Views, SQL-language and SQL-standard routines, nested queries, recursive and data-modifying CTEs, joins, aggregates, windows, set operations, casts, positional and named arguments, overloads, composite types, system columns, table functions, JSON_TABLE, XMLTABLE and DML. Fixtures check column lineage, catalog reclassification, evidence spans, and diagnostic order. |
| PL/pgSQL | The native statement walker handles scopes, declaration recovery, composite and transition records, mutations, procedure arguments, control flow and lexical fallback after parse errors. The recorded PostgreSQL 16 integration corpus includes 37 distinct PL/pgSQL routine owners. |
| Policies, indexes and triggers | The resolver analyzes whole-row references in predicates, nested queries, expression and partial indexes and exclusion constraints. |
| Snapshot commands | The wire encoder preserves Go field order and escaping. The reader, selector and traversal support the shared validation vectors. Offline differentials compare status, stdout and stderr. |
| Viewer | The executable embeds the existing viewer assets and opens its loopback server. The CLI interaction suite covers browser startup, file serving and shutdown. |
| Connections | Rust handles standard URIs, environment precedence, service files, pgpass, and common TLS modes. Advanced session selection, client certificate authentication, and selected driver-specific options use the Go helper. |
| Distribution | Local CLI builds, CLI ZIPs and platform VSIX packages use Rust as the entry point and place the Go compatibility helper next to it. macOS ARM64 packages and a Linux ARM64 native scan were verified locally. |

The public integration runner compared **119 capture variants** across PostgreSQL 16, 17, 18 and 19. PostgreSQL 16 supplied 29 variants. Each later major supplied 30. In native-only mode, every successful snapshot matched Go byte for byte after replacing its capture timestamp. The same fixture runs compared `refs` output, command exit status, stdout and stderr. **3,661 offline CLI comparisons** passed on five checked-in snapshots, covering find results, text and JSON references, both directions, multiple depths and structural export. Fourteen additional escaped-selector cases matched the exact output bytes.

Examples that can still select the compatibility helper include a view expanding a star from a source with unknown output width and a correlated subquery that requires nullable-column origins through several query levels. Connection options and platform packaging have separate coverage limits in the ledger.

The timing protocol and release results are in the [speed comparison](bench/README.md).

## Reproduce the comparison

The fixture runner reads `PGVIZ_BINARY`. The comparison wrapper runs each command twice against the same live fixture, compares status and output streams, and compares snapshot bytes after replacing only the capture timestamp. Setting `PGVIZ_ANALYZER=native` verifies that the Go helper was unnecessary for the Rust half.

```sh
mise x rust@1.97.1 -- cargo test --locked --manifest-path rust/Cargo.toml
mise x rust@1.97.1 -- cargo clippy --locked --manifest-path rust/Cargo.toml --all-targets -- -D warnings
CGO_ENABLED=0 mise exec -- go build -trimpath -o rust/target/release/postgres-viz-go .
PGVIZ_GO="$PWD/rust/target/release/postgres-viz-go" \
PGVIZ_RUST="$PWD/rust/target/release/postgres-viz-rs" \
PGVIZ_BINARY="$PWD/rust/tests/compare_scan.py" \
PGVIZ_ANALYZER=native PGVIZ_POSTGRES_MAJOR=16 mise exec -- node scripts/test-db.mjs
mise exec -- node test/cli.mjs rust/target/release/postgres-viz-rs
```

Choose `17`, `18` or `19` for the other supported server majors. The runner starts and cleans up its own database container when `DATABASE_URL` is unset.
